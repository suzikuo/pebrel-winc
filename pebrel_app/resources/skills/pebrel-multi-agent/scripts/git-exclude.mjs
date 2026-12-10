import fs from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { linuxToWslUnc } from "../v2/wsl-env.mjs";

/** Append the project-local ignore rule. The returned function can undo our write. */
export function ensureGitExclude(projectRoot, wsl = null) {
  const guest = wsl && process.platform === "win32";
  const args = ["-C", guest ? wsl.linux_root : projectRoot, "rev-parse", "--git-common-dir"];
  const command = guest ? "wsl.exe" : "git";
  const argv = guest ? ["-d", wsl.distro, "--cd", "/", "--exec", "env", "LC_ALL=C", "git", ...args] : args;
  const result = spawnSync(command, argv, {
    encoding: "utf8", windowsHide: true, timeout: 5000, env: { ...process.env, LC_ALL: "C" },
  });
  if (result.status !== 0) {
    if (result.stderr?.includes("not a git repository")) return () => {};
    if (result.error?.code === "ENOENT" && !fs.existsSync(path.join(projectRoot, ".git"))) return () => {};
    throw new Error(result.error?.message || result.stderr?.trim() || "Git directory lookup failed");
  }
  const dir = result.stdout.trim();
  const gitDir = guest ? linuxToWslUnc(path.posix.resolve(wsl.linux_root, dir), wsl.distro) : path.resolve(projectRoot, dir);
  const file = path.join(gitDir, "info", "exclude");
  const info = fs.lstatSync(file, { throwIfNoEntry: false });
  if (info && !info.isFile()) throw new Error("Git exclude is not a regular file");
  const previous = info ? fs.readFileSync(file) : Buffer.alloc(0);
  const text = previous.toString("utf8");
  if (/^\/?\.agent-bus\/\r?$/m.test(text)) return () => {};
  const prefix = text && !text.endsWith("\n") ? "\n" : "";
  const suffix = Buffer.from(`${prefix}.agent-bus/\n`);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.appendFileSync(file, suffix);
  return () => {
    if (!fs.readFileSync(file).equals(Buffer.concat([previous, suffix]))) return;
    if (info) fs.truncateSync(file, previous.length);
    else fs.unlinkSync(file);
  };
}
