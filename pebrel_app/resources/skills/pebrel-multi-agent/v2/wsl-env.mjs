// WSL adapter layer (zero-dependency, pure helpers).
// Shared by scripts/team.mjs, v2/orch-daemon.mjs, v2/board.mjs (and later Wave2
// orch-hub/orch-mcp). All Windows behaviour is preserved byte-for-byte: every
// WSL-specific branch is gated behind isWsl()/opts.wsl.

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import crypto from "node:crypto";
import { spawnSync } from "node:child_process";

export const NODE_MIN_MAJOR = 24;
export const WSL_UNC_PREFIX = "\\\\wsl.localhost\\";

// Login-shell wrapper: restores nvm/fnm/volta hand-installed bins for CLIs whose
// PATH bootstrap lives in interactive ~/.bashrc, publishes OSC 7 so Pebrel learns
// view.cwd, then execs the real command with positional args (zero escaping).
const LOGIN_WRAP_SCRIPT = [
  'for _d in "$HOME/.local/bin" "$HOME/.npm-global/bin" "$HOME/.cargo/bin" "$HOME/.nvm/current/bin"; do',
  '  [ -d "$_d" ] && case ":$PATH:" in *":$_d:"*) ;; *) PATH="$_d:$PATH" ;; esac;',
  "done",
  "export PATH",
  `printf '\\033]7;file://%s%s\\007' "\${HOSTNAME:-wsl}" "$PWD"`,
  'exec "$@"',
].join("\n");
export { LOGIN_WRAP_SCRIPT };

function wslError(code, message) {
  const err = new Error(message || code);
  err.code = code;
  return err;
}

export function isWsl(env = process.env, opts = {}) {
  const platform = opts.platform || process.platform;
  if (platform !== "linux") return false;
  if (env && (env.WSL_DISTRO_NAME || env.WSL_INTEROP)) return true;
  try {
    return /microsoft/i.test(fs.readFileSync("/proc/version", "utf8"));
  } catch {
    return false;
  }
}

export function wslDistro(env = process.env) {
  const name = env?.WSL_DISTRO_NAME ? String(env.WSL_DISTRO_NAME).trim() : "";
  return name || null;
}

export function wslUser(env = process.env) {
  try {
    const name = os.userInfo().username;
    if (name) return name;
  } catch {}
  return env?.USER || env?.USERNAME || null;
}

// Validates WSL interop (needed to execute /mnt/.../pebrel.exe from inside WSL).
// `dir` is injectable so tests can point at a temp binfmt_misc imitation.
export function checkWslInterop({ dir = "/proc/sys/fs/binfmt_misc" } = {}) {
  for (const name of ["WSLInterop", "WSLInterop-late"]) {
    const file = path.join(dir, name);
    let text;
    try {
      text = fs.readFileSync(file, "utf8");
    } catch {
      continue;
    }
    if (/^enabled\s*$/m.test(text)) return { ok: true, path: file };
    return {
      ok: false,
      code: "wsl_interop_disabled",
      path: file,
      message: `WSL 互操作已被禁用（${file}）。请在 /etc/wsl.conf 设置 [interop] enabled=true，然后在 Windows 执行 wsl --shutdown 重启发行版。`,
    };
  }
  return {
    ok: false,
    code: "wsl_interop_missing",
    path: dir,
    message: `未找到 WSL 互操作入口（${path.join(dir, "WSLInterop")}）。请检查 /etc/wsl.conf 是否启用 [interop]，或在发行版内确认 WSLInterop 已注册。`,
  };
}

// Platform-aware `pebrel` resolver.
// - Windows: explicit PEBREL_CLI/NEBULA_CLI, then absolute `pebrel.exe` from PATH
//   (skips `pebrel.com`/`.cmd` console shims that cause the black-flash regression).
// - WSL: PEBREL_CLI -> PEBREL_CLI_NEBULA/NEBULA_CLI -> PEBREL_BIN_DIR/pebrel.exe
//   -> PATH pebrel.exe (WSLENV `/p` translates these to /mnt/<drive>/...).
export function resolvePebrelCli(env = process.env, opts = {}) {
  const platform = opts.platform || process.platform;
  const wsl = opts.wsl != null ? Boolean(opts.wsl) : isWsl(env, { platform });
  const explicit = env?.PEBREL_CLI;
  if (explicit) return explicit;

  if (wsl) {
    const alt = env.PEBREL_CLI_NEBULA || env.NEBULA_CLI;
    if (alt) return alt;
    if (env.PEBREL_BIN_DIR) {
      const candidate = path.join(String(env.PEBREL_BIN_DIR), "pebrel.exe");
      try {
        if (fs.statSync(candidate).isFile()) return candidate;
      } catch {}
    }
    const fromPath = scanPathForPebrelExe(env);
    return fromPath || "pebrel.exe";
  }

  if (env?.NEBULA_CLI) return env.NEBULA_CLI;
  if (platform === "win32") {
    const fromPath = scanPathForPebrelExe(env);
    if (fromPath) return fromPath;
  }
  return "pebrel";
}

function scanPathForPebrelExe(env) {
  for (const dir of String(env?.PATH || "").split(path.delimiter)) {
    if (!dir) continue;
    const candidate = path.join(dir, "pebrel.exe");
    try {
      if (fs.statSync(candidate).isFile()) return candidate;
    } catch {}
  }
  return null;
}

export function linuxToWslUnc(linuxPath, distro) {
  const d = String(distro || "").trim();
  if (!d) throw wslError("wsl_distro_required", "linuxToWslUnc requires a distro name");
  const raw = String(linuxPath || "").replace(/\\/g, "/");
  if (!raw.startsWith("/")) throw wslError("linux_path_required", `not an absolute Linux path: ${linuxPath}`);
  const parts = raw.split("/").filter(Boolean);
  return `${WSL_UNC_PREFIX}${d}${parts.length ? `\\${parts.join("\\")}` : ""}`;
}

export function wslUncToLinux(uncPath) {
  const raw = String(uncPath || "").replace(/\//g, "\\");
  const m = /^\\\\wsl(?:\$|\.localhost)\\([^\\]+)(?:\\(.*))?$/i.exec(raw);
  if (!m) return null;
  const rest = String(m[2] || "")
    .split("\\")
    .filter(Boolean)
    .join("/");
  return { distro: m[1], guest: `/${rest}` };
}

export function winToWslMount(winPath) {
  const m = /^([A-Za-z]):[\\/](.*)$/.exec(String(winPath || ""));
  if (!m) return null;
  const rest = m[2].replace(/\\/g, "/");
  return `/mnt/${m[1].toLowerCase()}${rest ? `/${rest}` : ""}`;
}

// Wraps a command argv into a WSL-native Pebrel tab launch (spec §2.3).
// Returns `argv` (the `--command` payload), `tabArgs` (full `tab new` argv),
// and `tabCwd` (null when the cwd had to travel as a positional argument).
export function wrapWslTabCommand(cmdArgv, { distro, cwd = process.cwd(), envVars = null } = {}) {
  const argvIn = Array.isArray(cmdArgv) ? cmdArgv.map(String) : [];
  if (argvIn.length === 0) throw wslError("empty_command", "wrapWslTabCommand requires a non-empty argv");
  const d = String(distro || "").trim();
  if (!d) throw wslError("wsl_distro_required", "WSL_DISTRO_NAME is required to open a WSL tab");
  const targetCwd = String(cwd || "").trim();
  if (!targetCwd) throw wslError("wsl_cwd_required", "wrapWslTabCommand requires a target cwd");

  const envPairs =
    envVars && typeof envVars === "object"
      ? Object.entries(envVars)
          .filter(([k]) => k)
          .map(([k, v]) => `${k}=${v}`)
      : [];
  const execTarget = envPairs.length ? ["env", ...envPairs, ...argvIn] : [...argvIn];

  // Pebrel's shell_launch rejects startup args containing quotes/control chars.
  const needsCwdArg = /["\x00-\x1f]/.test(targetCwd);
  const script = needsCwdArg ? `cd -- "$1" && shift\n${LOGIN_WRAP_SCRIPT}` : LOGIN_WRAP_SCRIPT;

  const argv = ["wsl.exe", "-d", d];
  if (!needsCwdArg) argv.push("--cd", targetCwd);
  argv.push("--", "bash", "-lc", script, "_");
  if (needsCwdArg) argv.push(targetCwd);
  argv.push(...execTarget);

  const tabCwd = needsCwdArg ? null : targetCwd;
  const tabArgs = ["tab", "new", ...(tabCwd ? ["--cwd", tabCwd] : []), "--command", ...argv];
  return { argv, tabArgs, tabCwd, cwd: targetCwd, distro: d, script, execTarget };
}

// Locates the Windows-side `<USERPROFILE>\.pebrel-orch` directory from WSL.
// Priority: ORCH_HUB_DIR -> PEBREL_ORCH_HUB_DIR -> `cmd.exe /c echo %USERPROFILE%`.
let cachedWindowsHubDir;
export function resolveWindowsHubDir(env = process.env, opts = {}) {
  if (!opts.fresh && cachedWindowsHubDir !== undefined) return cachedWindowsHubDir;
  const explicit = String(env?.ORCH_HUB_DIR || env?.PEBREL_ORCH_HUB_DIR || "").trim();
  let result = null;
  if (explicit) {
    result = /^[A-Za-z]:[\\/]/.test(explicit) ? winToWslMount(explicit) : explicit;
  } else {
    let winHome = String(env?.USERPROFILE || "").trim();
    if (!winHome) {
      try {
        const r = spawnSync("cmd.exe", ["/c", "echo %USERPROFILE%"], {
          encoding: "utf8",
          windowsHide: true,
          timeout: 5000,
        });
        winHome = String(r.stdout || "").trim();
      } catch {}
    }
    const mount = /^[A-Za-z]:[\\/]/.test(winHome) ? winToWslMount(winHome) : null;
    if (mount) result = `${mount}/.pebrel-orch`;
  }
  cachedWindowsHubDir = result;
  return result;
}

// Short stable hash used in DrvFs beacon filenames (`<distro>--<sha256_8(linux_root)>.json`).
export function sha256_8(input) {
  return crypto.createHash("sha256").update(String(input ?? "")).digest("hex").slice(0, 8);
}

export function nodeVersionOk(version = process.versions.node) {
  const major = Number.parseInt(String(version).split(".")[0], 10);
  return Number.isFinite(major) && major >= NODE_MIN_MAJOR;
}

export function nodeVersionError(version = process.versions.node) {
  if (nodeVersionOk(version)) return null;
  return {
    ok: false,
    code: "node_version_unsupported",
    required: `>=${NODE_MIN_MAJOR}`,
    actual: String(version),
    message: `Node.js ${version} 过旧（需要 >= ${NODE_MIN_MAJOR}，node:sqlite 依赖）。请升级 WSL/宿主 Node 后重试。`,
  };
}