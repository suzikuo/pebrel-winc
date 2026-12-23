// Run with node --test pebrel_app/tests/teams-mention-routing.mjs.
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { OrchStore } from "../resources/skills/pebrel-multi-agent/v2/db.mjs";
import { mentionTargets } from "../resources/skills/pebrel-multi-agent/v2/mentions.mjs";

const fixtures = JSON.parse(fs.readFileSync(
  new URL("./fixtures/teams-mention-routing.json", import.meta.url), "utf8",
));
const members = ["pm", "qa", "dev"];

test("shared Teams mention fixtures match runtime routing, receipts and joint review", (t) => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "pebrel-mention-routing-"));
  const store = new OrchStore(path.join(directory, "state.sqlite"));
  t.after(() => {
    store.close();
    fs.rmSync(directory, { recursive: true, force: true });
  });
  members.forEach((id, index) => store.upsertMember({
    id, role: id, cli: "pi", state: "idle", pane_id: index + 1,
  }));
  store.ensureThread({ id: "general", kind: "team" });
  for (const { body, ids, broadcast = false, joint } of fixtures) {
    assert.deepEqual(mentionTargets(body, members), { ids, broadcast }, body);
    const input = { thread_id: "general", from_id: "human", to_id: "all", body };
    const expected = Object.fromEntries((broadcast ? members : ids).map((id) => [id, "queued"]));
    const ordinary = store.sendMessage(input);
    assert.deepEqual(JSON.parse(store.getMessage(ordinary.id).receipts_json), expected, body);
    const { message, joint_review } = store.sendJointMessage(input);
    assert.deepEqual(JSON.parse(store.getMessage(message.id).receipts_json), expected, body);
    assert.equal(Boolean(joint_review), joint, body);
  }
});
