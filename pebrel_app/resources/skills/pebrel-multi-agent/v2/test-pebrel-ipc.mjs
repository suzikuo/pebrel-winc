import assert from "node:assert/strict";
import { once } from "node:events";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { createServer } from "node:net";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { PebrelAgentSession } from "./pebrel-agent-session.mjs";
import { PebrelRuntimeClient, resolveRuntimeEndpoint } from "./pebrel-runtime-client.mjs";

const token = "0".repeat(32);
const base = { protocol: "nebula.runtime", version: 1 };
const targets = ["agy", "qodercli", "pi"].map((kind, index) => ({ id: index + 1, task_state: "idle",
  state_change_seq: 1, title: "shell", agent: { kind, session_id: `test-agent-${index + 1}` } }));
const asTarget = (pane) => ({ ...pane, pane_id: pane.id, window_id: 1 });

function state(revision, panes, exits = []) {
  return { revision, windows: [{ id: 1, tabs: [{ index: 0, panes }] }], pane_lifecycles: exits };
}

function wire(socket, payload) {
  socket.write(JSON.stringify({ ...base, ...payload }) + "\n");
}

function publish(socket, snapshot) {
  for (const item of snapshot.pane_lifecycles) {
    wire(socket, { event: "process_exited", revision: snapshot.revision, data: item });
  }
  wire(socket, { event: "runtime.snapshot", revision: snapshot.revision, data: snapshot });
}

test("discovery reads the resident version suffix and keeps explicit pins isolated", async (t) => {
  const directory = mkdtempSync(path.join(tmpdir(), "pebrel-runtime-discovery-"));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const filename = path.join(directory, "runtime.port");
  writeFileSync(filename, `49811 ${token} 1\n`);
  const env = { PEBREL_RUNTIME_ENDPOINT: "resident", PEBREL_RUNTIME_PORT_FILE: filename };
  assert.deepEqual(await resolveRuntimeEndpoint(env), { port: 49811, token });
  assert.equal(await resolveRuntimeEndpoint({ ...env, PEBREL_RUNTIME_ENDPOINT: "invalid" }), null);
  assert.equal(await resolveRuntimeEndpoint({ ...env, NEBULA_PANE_REMOTE: "1" }), null);
});

test("one duplex socket serves AgentSession turns and exit evidence across reconnect", async (t) => {
  const initial = state(1, targets);
  const running = targets.map((p) => ({ ...p, task_state: "running", state_change_seq: 2 }));
  const attention = { ...running[0], task_state: "attention", state_change_seq: 3,
    agent: { ...running[0].agent, attention_kind: "permission" } };
  const finished = { ...running[0], task_state: "finished", state_change_seq: 4 };
  const zero = { window_id: 1, pane_id: 2, pid: 101, sequence: 1, event: "exited", exit_code: 0 };
  const nonzero = { window_id: 1, pane_id: 3, pid: 102, sequence: 2, event: "exited", exit_code: 17 };
  let connections = 0;
  let turnCount = 0;
  const sockets = new Set();
  const server = createServer((socket) => {
    connections++;
    sockets.add(socket);
    socket.on("close", () => sockets.delete(socket));
    createInterface({ input: socket }).on("line", (line) => {
      const request = JSON.parse(line);
      assert.equal(request.token, token);
      const reply = (result) => wire(socket, { id: request.id, ok: true, result });
      if (request.method === "runtime.connect") {
        const resumed = connections === 2;
        assert.equal(request.params.since_revision, resumed ? 4 : null);
        reply({ resumed });
        if (resumed) publish(socket, state(5, [finished], [zero, nonzero]));
        else publish(socket, initial);
        wire(socket, { event: "runtime.synced", revision: resumed ? 5 : 1, data: null });
      } else if (request.method === "agent.send_turn") {
        const target = targets[turnCount++];
        assert.deepEqual(request.params.expected, { kind: target.agent.kind, session_id: target.agent.session_id, state_change_seq: 1 });
        if (turnCount === 1) {
          publish(socket, state(2, running));
          publish(socket, state(3, [attention, ...running.slice(1)]));
          publish(socket, state(4, [finished, running[2]], [zero]));
        }
        if (turnCount === 3) socket.destroy(); // input was received, its result was lost
        else reply({ accepted: true });
      } else if (request.method === "runtime.snapshot") {
        reply(connections === 1 ? initial : state(5, [finished], [zero, nonzero]));
      } else {
        assert.fail(`Unexpected method ${request.method}`);
      }
    });
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const client = new PebrelRuntimeClient({ endpoint: () => ({ port: server.address().port, token }) });
  const session = new PebrelAgentSession({ client });
  t.after(() => {
    session.stop();
    for (const socket of sockets) socket.destroy();
    return new Promise((resolve) => server.close(resolve));
  });
  const permissionAsks = [];
  const turnsEnded = [];
  const exits = [];
  session.on("permission_ask", (p) => permissionAsks.push(p.pane_id));
  session.on("turn_end", (p) => turnsEnded.push(p.pane_id));
  session.on("process_exit", (p) => exits.push([p.pane_id, p.pid, p.exit_code]));

  const results = await Promise.all(Array.from({ length: 24 }, () => session.list()));
  assert.ok(results.every((r) => r.ok));
  assert.equal(connections, 1);
  assert.equal((await session.send_turn(asTarget(targets[0]), "test agy")).ok, true);
  assert.equal((await session.send_turn(asTarget(targets[1]), "test qodercli")).ok, true);
  const lost = await session.send_turn(asTarget(targets[2]), "test pi");
  assert.equal(lost.error.code, "runtime_connection_lost");
  assert.equal(lost.error.uncertain, true);
  assert.equal(session.canUseLegacy(lost), false);
  assert.equal((await session.list()).result.revision, 5);
  assert.equal(connections, 2);
  assert.equal(turnCount, 3);
  assert.deepEqual(permissionAsks, [1]);
  assert.deepEqual(turnsEnded, [1]);
  assert.deepEqual(exits, [[2, 101, 0], [3, 102, 17]]);
});
