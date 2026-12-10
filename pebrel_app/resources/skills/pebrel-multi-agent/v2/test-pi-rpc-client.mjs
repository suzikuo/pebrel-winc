import assert from 'node:assert/strict';
import { once, EventEmitter } from 'node:events';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { finished, PassThrough, Writable } from 'node:stream';
import { setImmediate } from 'node:timers/promises';
import { test } from 'node:test';
import { PiRpcClient } from './pi-rpc-client.mjs';

class FakePi extends EventEmitter {
  records = [];
  stdout = new PassThrough();
  stderr = new PassThrough();
  kills = [];
  onWrite;
  stdin = new Writable({
    highWaterMark: 1,
    write: (chunk, _encoding, done) => {
      assert.ok(chunk.toString().endsWith('\n'));
      this.records.push(JSON.parse(chunk.toString()));
      if (this.onWrite) this.onWrite(done);
      else done();
    },
  });

  send(record, eol = '\n') {
    this.stdout.write(JSON.stringify(record) + eol);
  }

  respond(index, fields = {}) {
    const { id, type: command } = this.records[index];
    this.send({ type: 'response', id, command, success: true, ...fields });
  }

  finish(code, signal = null, beforeClose) {
    const streams = [this.stdout, this.stderr];
    let remaining = streams.length;
    for (const stream of streams) {
      const cleanup = finished(stream, () => {
        cleanup();
        if (--remaining === 0) this.emit('close', code, signal);
      });
    }
    this.emit('exit', code, signal);
    beforeClose?.();
    for (const stream of streams) stream.end();
    this.stdin.destroy();
  }

  kill(signal) {
    this.kills.push(signal);
    this.finish(null, signal);
  }
}

function harness(t, options) {
  const child = new FakePi();
  const client = new PiRpcClient({ child, ...options });
  t.after(async () => {
    child.stdin.once('finish', () => child.finish(0));
    await client.close();
  });
  return { child, client };
}

test('decodes split UTF-8 and CRLF and correlates responses arriving out of order', async (t) => {
  const { child, client } = harness(t);
  const all = [];
  const firstOnly = [];
  const unsubscribe = client.subscribe((event) => firstOnly.push(event));
  client.subscribe((event) => all.push(event));
  const prompt = client.prompt('源😀\u2028\u2029', { streamingBehavior: 'steer' });
  const state = client.request({ type: 'get_state', id: 'caller-defined' });
  await setImmediate();
  const [promptCommand, stateCommand] = child.records;
  assert.equal(promptCommand.message, '源😀\u2028\u2029');
  assert.equal(promptCommand.streamingBehavior, 'steer');
  assert.notEqual(promptCommand.id, stateCommand.id);
  assert.notEqual(stateCommand.id, 'caller-defined');

  const update = { type: 'message_update', assistantMessageEvent: { type: 'text_delta', delta: '你😀\u2028\u2029' } };
  const bytes = Buffer.from(JSON.stringify(update) + '\r\n');
  const split = bytes.indexOf(Buffer.from('😀')) + 1;
  child.stdout.write(bytes.subarray(0, split));
  assert.deepEqual(all, []);
  child.stdout.write(bytes.subarray(split, -1));
  assert.deepEqual(all, []);
  child.stdout.write(bytes.subarray(-1));
  unsubscribe();

  const agentEnd = { type: 'agent_end', messages: [], willRetry: true };
  const settled = { type: 'agent_settled', aborted: false };
  const future = { type: 'future_event', metadata: { value: 1 } };
  child.respond(1, { data: { isStreaming: true } });
  child.stdout.write([agentEnd, settled, future].map((event) => JSON.stringify(event) + '\n').join(''));
  child.respond(0, { data: { disposition: 'queued' } });
  assert.equal((await state).data.isStreaming, true);
  assert.equal((await prompt).data.disposition, 'queued');
  assert.deepEqual(all, [update, agentEnd, settled, future]);
  assert.deepEqual(firstOnly, [update]);
});

test('uses separate native steering, follow-up, abort, and dialog reply records', async (t) => {
  const { child, client } = harness(t);
  const events = [];
  client.subscribe((event) => events.push(event));
  const dialog = { type: 'extension_ui_request', method: 'confirm', id: 'dialog-uuid', title: 'Continue?', message: 'Confirm' };
  child.send(dialog);
  const reply = client.respondToExtensionUI(dialog.id, { confirmed: false });
  const requests = [client.steer('a'), client.followUp('b'), client.clearQueue(), client.abort()];
  await reply;
  await setImmediate();
  assert.deepEqual(events, [dialog]);
  assert.deepEqual(child.records[0], { type: 'extension_ui_response', id: dialog.id, confirmed: false });
  assert.deepEqual(child.records.slice(1).map(({ type, message }) => [type, message]), [
    ['steer', 'a'], ['follow_up', 'b'], ['clear_queue', undefined], ['abort', undefined],
  ]);
  for (let index = 1; index < child.records.length; index++) child.respond(index);
  await Promise.all(requests);
});

test('isolates command errors, request deadlines, and listener errors', async (t) => {
  const listenerErrors = [];
  const { child, client } = harness(t, { onListenerError: (error) => listenerErrors.push(error.message) });
  const seen = [];
  client.subscribe(() => { throw new Error('listener threw'); });
  client.subscribe(async () => { throw new Error('listener rejected'); });
  client.subscribe((event) => seen.push(event));
  const failed = assert.rejects(client.request({ type: 'set_model' }), (error) => {
    assert.equal(error.code, 'PI_RPC_COMMAND');
    assert.deepEqual(error.response, {
      type: 'response', id: child.records[0].id, command: 'set_model', success: false, error: 'unknown model',
    });
    return true;
  });
  const timedOut = assert.rejects(client.request({ type: 'get_state' }, { timeoutMs: 20 }), { code: 'PI_RPC_TIMEOUT' });
  const succeeds = client.request({ type: 'get_state' });
  await setImmediate();
  child.respond(0, { success: false, error: 'unknown model' });
  await Promise.all([failed, timedOut]);
  child.respond(1, { data: { stale: true } });
  child.send({ type: 'turn_end' });
  child.respond(2, { data: { stale: false } });
  assert.equal((await succeeds).data.stale, false);
  assert.deepEqual(listenerErrors, ['listener threw', 'listener rejected']);
  assert.deepEqual(seen, [{ type: 'turn_end' }]);
});

test('honors stdin backpressure and drops unsent commands after their deadlines', async (t) => {
  const { child, client } = harness(t);
  let firstWritten;
  child.onWrite = (done) => { firstWritten = done; };
  const first = client.request({ type: 'get_state' });
  const timeout = assert.rejects(client.steer('stale', { timeoutMs: 20 }), { code: 'PI_RPC_TIMEOUT' });
  const abort = client.abort();
  await timeout;
  assert.deepEqual(child.records.map(({ type }) => type), ['get_state']);
  child.onWrite = undefined;
  firstWritten();
  await setImmediate();
  assert.deepEqual(child.records.map(({ type }) => type), ['get_state', 'abort']);
  child.respond(1);
  child.respond(0);
  await Promise.all([first, abort]);
});

test('drains the last records after exit and rejects unresolved requests with the exit code', async (t) => {
  const { child, client } = harness(t);
  const events = [];
  client.subscribe((event) => events.push(event.type));
  const delivered = client.request({ type: 'get_state' });
  const pending = client.abort();
  const rejected = assert.rejects(pending, (error) => {
    assert.equal(error.code, 'PI_RPC_EXIT');
    assert.deepEqual(error.exit, { code: 7, signal: null, error: null, stderr: 'x'.repeat(8192) });
    return true;
  });
  await setImmediate();
  child.finish(7, null, () => {
    child.stderr.write('private-prefix' + 'x'.repeat(8192));
    child.respond(0, { data: { final: true } });
    child.send({ type: 'agent_settled', aborted: true });
  });
  assert.equal((await delivered).data.final, true);
  await rejected;
  assert.deepEqual(events, ['agent_settled']);
  assert.deepEqual(child.kills, []);
  assert.equal((await client.closed).error, null);
  await assert.rejects(client.abort(), { code: 'PI_RPC_CLOSED' });
});

for (const [name, action, expected] of [
  ['malformed JSON', (child) => child.stdout.write('plain text\n'), 'Malformed Pi stdout record'],
  ['invalid UTF-8', (child) => child.stdout.write(Buffer.from([0xff, 0x0a])), 'Malformed Pi stdout record'],
  ['wrong command for the ID', (child) => child.respond(0, { command: 'abort' }), 'Pi response command does not match get_state'],
  ['overlong frame', (child) => child.stdout.write('x'.repeat(513)), 'Pi stdout record exceeded 512 bytes'],
  ['truncated frame', (child) => child.stdout.end('{"type":"agent_settled"}'), 'Pi stdout ended in the middle of a record'],
]) {
  test(`treats ${name} as a terminal protocol failure`, async (t) => {
    const { child, client } = harness(t, { maxFrameBytes: 512 });
    const request = assert.rejects(client.request({ type: 'get_state' }), { code: 'PI_RPC_PROTOCOL', message: expected });
    await setImmediate();
    action(child);
    await request;
    const exit = await client.closed;
    assert.equal(exit.error.code, 'PI_RPC_PROTOCOL');
    assert.equal(exit.error.message, expected);
    assert.deepEqual(child.kills, ['SIGKILL']);
    await assert.rejects(client.abort(), { code: 'PI_RPC_PROTOCOL' });
  });
}

test('rejects all outstanding requests on a write failure', async (t) => {
  const { child, client } = harness(t);
  child.onWrite = (done) => done(new Error('broken pipe'));
  await Promise.all([client.abort(), client.followUp('unwritten')].map((request) => (
    assert.rejects(request, (error) => error.code === 'PI_RPC_TRANSPORT' && error.cause.message === 'broken pipe')
  )));
  assert.equal((await client.closed).signal, 'SIGKILL');
  assert.equal(child.records.length, 1);
});

for (const [pipe, closePipe] of [
  ['stdin', (child) => child.stdin.destroy()],
  ['stdout', (child) => child.stdout.end()],
]) {
  test(`reaps a process that keeps running after ${pipe} closes`, async (t) => {
    const { child, client } = harness(t, { shutdownGraceMs: 20 });
    const rejected = assert.rejects(client.abort(), { code: 'PI_RPC_TRANSPORT', message: `Pi ${pipe} closed while the process was still running` });
    await setImmediate();
    closePipe(child);
    await rejected;
    assert.equal((await client.closed).signal, 'SIGKILL');
  });
}

test('close sends EOF after queued writes, drains responses and is idempotent', async (t) => {
  const { child, client } = harness(t);
  child.stdin.once('finish', () => child.finish(0, null, () => child.respond(0)));
  const pending = client.abort();
  const closing = client.close();
  assert.equal(client.close(), closing);
  await assert.rejects(client.abort(), { code: 'PI_RPC_CLOSED' });
  assert.equal((await pending).command, 'abort');
  assert.equal((await closing).code, 0);
  assert.deepEqual(child.kills, []);
});

test('close kills an unresponsive subprocess after the grace period', async (t) => {
  const { child, client } = harness(t, { shutdownGraceMs: 20 });
  const rejected = assert.rejects(client.abort(), { code: 'PI_RPC_EXIT' });
  child.stdin.once('finish', () => assert.equal(child.records.length, 1));
  const closing = client.close();
  await rejected;
  assert.deepEqual(await closing, { code: null, signal: 'SIGKILL', error: null, stderr: '' });
});

test('reports a real spawn failure and rejects the readiness request', async () => {
  const client = new PiRpcClient({ executable: join(tmpdir(), 'pebrel-pi-rpc-missing', 'pi') });
  await assert.rejects(client.request({ type: 'get_state' }), (error) => (
    error.code === 'PI_RPC_TRANSPORT' && error.cause.code === 'ENOENT'
  ));
  assert.equal((await client.closed).error.cause.code, 'ENOENT');
});

const cliEntry = process.env.PEBREL_TEST_PI_CLI;
const liveModel = process.env.PEBREL_TEST_PI_MODEL === '1';

test('native Pi accepts concurrent requests, queues, aborts, and supports extension dialogs', { skip: !cliEntry, timeout: 30_000 }, async (t) => {
  const cwd = await mkdtemp(join(tmpdir(), 'pebrel-pi-rpc-'));
  const extensionPath = join(cwd, 'confirm.mjs');
  await writeFile(extensionPath, `export default (pi) => {
    pi.registerCommand('rpc-contract-confirm', {
      description: 'Exercise the RPC confirm protocol',
      handler: async (_args, ctx) => {
        const allowed = await ctx.ui.confirm('Allow test action?', 'RPC contract probe');
        ctx.ui.notify(allowed ? 'allowed' : 'denied', 'info');
      },
    });
  };\n`);
  const client = new PiRpcClient({
    executable: process.execPath,
    prefixArgs: [cliEntry],
    cwd,
    args: ['--no-session', '--no-extensions', '--no-mcp', '--no-tools', '--no-skills', '--no-prompt-templates', '--no-context-files', '--extension', extensionPath],
  });
  t.after(async () => {
    await client.close();
    await rm(cwd, { recursive: true, force: true });
  });
  const events = new EventEmitter();
  client.subscribe((event) => { events.emit(event.type, event); });
  const [state, messages] = await Promise.all([
    client.request({ type: 'get_state' }), client.request({ type: 'get_messages' }),
  ]);
  assert.equal(state.data.isStreaming, false);
  assert.equal(typeof state.data.sessionId, 'string');
  assert.deepEqual(messages.data.messages, []);
  assert.equal((await client.steer('待转向')).data.disposition, 'queued');
  assert.equal((await client.followUp('待追问')).data.disposition, 'queued');
  assert.deepEqual((await client.clearQueue()).data, { steering: ['待转向'], followUp: ['待追问'] });
  assert.equal((await client.abort()).success, true);
  await assert.rejects(client.request({ type: 'permission_response' }), { code: 'PI_RPC_COMMAND', message: /Unknown command/ });

  const confirmation = once(events, 'extension_ui_request', { signal: t.signal });
  const handled = client.prompt('/rpc-contract-confirm');
  // A command failure should fail the test even if Pi never opens the dialog.
  const dialogOrFailure = handled.then(() => confirmation);
  const [dialog] = await Promise.race([confirmation, dialogOrFailure]);
  assert.equal(dialog.method, 'confirm');
  assert.equal(dialog.title, 'Allow test action?');
  const notification = once(events, 'extension_ui_request', { signal: t.signal });
  const [result, [notice]] = await Promise.all([
    client.respondToExtensionUI(dialog.id, { confirmed: false }).then(() => handled),
    notification,
  ]);
  assert.equal(result.data.disposition, 'handled');
  assert.equal(notice.method, 'notify');
  assert.equal(notice.message, 'denied');

  if (liveModel) {
    const settled = once(events, 'agent_settled', { signal: t.signal });
    const deltas = [];
    const collectDelta = ({ assistantMessageEvent }) => {
      if (assistantMessageEvent.type === 'text_delta') {
        deltas.push(assistantMessageEvent.delta);
        events.emit('text_delta');
      }
    };
    events.on('message_update', collectDelta);
    assert.ok(state.data.model, 'Pi needs a preconfigured model and usable credentials');
    const [response, [completion]] = await Promise.all([
      client.prompt('Reply with exactly this token: PEBREL_RPC_OK'), settled,
    ]);
    assert.equal(response.data.disposition, 'started');
    assert.equal(completion.aborted, false);
    const last = (await client.request({ type: 'get_messages' })).data.messages.at(-1);
    assert.ok(deltas.length > 0, `Expected streamed text. Assistant stop reason: ${last?.stopReason}`);
    assert.equal(deltas.join('').trim(), 'PEBREL_RPC_OK');
    assert.equal(last.stopReason, 'stop');
    t.diagnostic(`Model turn emitted ${deltas.length} text delta(s), stopReason=stop, agent_settled.aborted=false`);

    const firstDelta = once(events, 'text_delta', { signal: t.signal });
    const abortSettled = once(events, 'agent_settled', { signal: t.signal });
    const abortActiveRun = async () => {
      const [promptResponse] = await Promise.all([
        client.prompt('Write out the integers from 1 to 1500 with one number per line. Start directly at 1.'),
        firstDelta,
      ]);
      assert.equal(promptResponse.data.disposition, 'started');
      const [steer, followUp] = await Promise.all([client.steer('Switch to letters.'), client.followUp('Say done.')]);
      assert.equal(steer.data.disposition, 'queued');
      assert.equal(followUp.data.disposition, 'queued');
      assert.deepEqual((await client.clearQueue()).data, { steering: ['Switch to letters.'], followUp: ['Say done.'] });
      assert.equal((await client.abort()).success, true);
    };
    const [, [aborted]] = await Promise.all([abortActiveRun(), abortSettled]);
    assert.equal(aborted.aborted, true);
    assert.equal((await client.request({ type: 'get_state' })).data.isStreaming, false);
    t.diagnostic('Active stream accepted steer and follow_up, cleared both, then settled with aborted=true');
  }

  const exit = await client.close();
  assert.equal(exit.signal, null);
  assert.equal(exit.error, null);
  // Reproduced with raw NDJSON pipes after abort, independent of this client.
  const windowsAbortCrash = liveModel && process.platform === 'win32' && process.version === 'v24.12.0'
    && exit.code === 0xc0000409 && exit.stderr.includes('!(handle->flags & UV_HANDLE_CLOSING)');
  if (windowsAbortCrash) {
    t.diagnostic('Pi exited with 0xc0000409 and the Windows libuv UV_HANDLE_CLOSING assertion after abort');
  } else {
    assert.equal(exit.code, 0, `Unexpected Pi process exit signal=${exit.signal}, stderr bytes=${Buffer.byteLength(exit.stderr)}`);
  }
});
