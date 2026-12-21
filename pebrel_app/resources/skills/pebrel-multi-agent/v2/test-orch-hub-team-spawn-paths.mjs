import assert from "node:assert/strict";
import test from "node:test";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { hasWslDaemonSpawnEndpoint, resolveTeamSpawnScriptPath } from "./orch-hub.mjs";

const V2_DIR = path.dirname(fileURLToPath(import.meta.url));

test("WSL online spawn uses the daemon and offline fallback resolves to the packaged v2 team entry", () => {
  assert.equal(hasWslDaemonSpawnEndpoint("http://127.0.0.1:4319"), true);
  assert.equal(hasWslDaemonSpawnEndpoint("  "), true);
  assert.equal(hasWslDaemonSpawnEndpoint(null), false);

  assert.equal(
    resolveTeamSpawnScriptPath({ wsl: true, env: {} }),
    ".agents/skills/pebrel-multi-agent/v2/team.mjs",
  );
  assert.equal(resolveTeamSpawnScriptPath({ env: {} }), path.join(V2_DIR, "team.mjs"));
  assert.equal(
    resolveTeamSpawnScriptPath({ wsl: true, env: { ORCH_WSL_TEAM_SCRIPT: "/opt/custom/team.mjs" } }),
    "/opt/custom/team.mjs",
  );
  assert.equal(
    resolveTeamSpawnScriptPath({ env: { ORCH_TEAM_SPAWN_SCRIPT: "C:\\custom\\team.mjs" } }),
    "C:\\custom\\team.mjs",
  );
});
