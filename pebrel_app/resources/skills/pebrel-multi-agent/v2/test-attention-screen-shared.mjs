import assert from "node:assert/strict";
import test from "node:test";
import { parseAttentionScreen } from "./attention-screen.mjs";

test("v2 attention parser recognizes approval prompts", () => {
  const parsed = parseAttentionScreen("Permission Required\nTool: Bash\nCommand: npm test\n> Yes");
  assert.equal(parsed.kind, "command");
  assert.equal(parsed.provider, "qoder");
  assert.equal(parsed.command, "npm test");
});
