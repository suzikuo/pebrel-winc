import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export function isMain(moduleUrl) {
  const entry = process.argv[1];
  if (!entry) return false;
  const modulePath = fileURLToPath(moduleUrl);
  // Node resolves the loaded module's symlinks by default, but preserves argv[1].
  try {
    return fs.realpathSync(entry) === fs.realpathSync(modulePath);
  } catch {
    return path.resolve(entry) === path.resolve(modulePath);
  }
}
