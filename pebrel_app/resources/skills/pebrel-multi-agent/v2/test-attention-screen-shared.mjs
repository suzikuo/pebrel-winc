import assert from "node:assert/strict";
import test from "node:test";
import { parseAttentionScreen as parseShared } from "./attention-screen.mjs";
import { parseAttentionScreen as parseLegacy } from "../scripts/coord-wait.mjs";

test("retained coord-wait uses the shared v2 attention parser", () => {
  assert.strictEqual(parseLegacy, parseShared);
  const parsed = parseLegacy("Permission Required\nTool: Bash\nCommand: npm test\n> Yes");
  assert.equal(parsed.kind, "command");
  assert.equal(parsed.provider, "qoder");
  assert.equal(parsed.command, "npm test");
});
