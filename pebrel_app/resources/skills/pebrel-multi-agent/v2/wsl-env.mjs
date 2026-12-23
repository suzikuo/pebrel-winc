// WSL adapter layer (zero-dependency, pure helpers).
// Shared by v2/team.mjs, v2/orch-daemon.mjs, v2/board.mjs (and later Wave2
// orch-hub/orch-mcp). All Windows behaviour is preserved byte-for-byte: every
// WSL-specific branch is gated behind isWsl()/opts.wsl.

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import crypto from "node:crypto";
import { execFile, spawnSync } from "node:child_process";
import { promisify } from "node:util";

const execFileAsync = promisify(execFile);

export const NODE_MIN_MAJOR = 24;
export const WSL_UNC_PREFIX = "\\\\wsl.localhost\\";

export const WSL_HOST_TIMINGS = Object.freeze({
  healthTimeoutMs: 500,
  retireTimeoutMs: 3000,
  startTimeoutMs: 3000,
  cleanupTimeoutMs: 1000,
  pollMs: 50,
  staleGraceMs: 1000,
  ensureOverheadMs: 2400,
});
export const WSL_HOST_MAX_HOLD_MS =
  WSL_HOST_TIMINGS.healthTimeoutMs +
  WSL_HOST_TIMINGS.retireTimeoutMs +
  WSL_HOST_TIMINGS.startTimeoutMs +
  WSL_HOST_TIMINGS.cleanupTimeoutMs;
export const WSL_HOST_LOCK_STALE_MS =
  WSL_HOST_MAX_HOLD_MS + WSL_HOST_TIMINGS.staleGraceMs;
export const WSL_HOST_LOCK_WAIT_MS =
  WSL_HOST_LOCK_STALE_MS + WSL_HOST_TIMINGS.pollMs * 2;
// Covers fast-path probe + max lock wait + own retire/start/cleanup hold + CLI/WSL startup slack.
export const WSL_HOST_ENSURE_TIMEOUT_MS =
  WSL_HOST_TIMINGS.healthTimeoutMs +
  WSL_HOST_LOCK_WAIT_MS +
  WSL_HOST_MAX_HOLD_MS +
  WSL_HOST_TIMINGS.ensureOverheadMs;

// Login-shell wrapper: restores nvm/fnm/volta hand-installed bins for CLIs whose
// PATH bootstrap lives in interactive ~/.bashrc, publishes OSC 7 so Pebrel learns
// view.cwd, then execs the real command with positional args (zero escaping).
const LOGIN_PATH_SCRIPT = [
  'for _d in "$HOME"/.nvm/versions/node/*/bin; do',
  '  [ -d "$_d" ] && case ":$PATH:" in *":$_d:"*) ;; *) PATH="$PATH:$_d" ;; esac;',
  'done',
  'for _d in "$HOME/.bun/bin" "$HOME/.local/bin" "$HOME/.npm-global/bin" "$HOME/.cargo/bin" "$HOME/.nvm/current/bin" "${PEBREL_WSL_BIN_DIR:-}"; do',
  '  [ -d "$_d" ] && case ":$PATH:" in *":$_d:"*) ;; *) PATH="$_d:$PATH" ;; esac;',
  "done",
  "export PATH",
].join("\n");
const LOGIN_WRAP_SCRIPT = [
  LOGIN_PATH_SCRIPT,
  `printf '\\033]7;file://%s%s\\007' "\${HOSTNAME:-wsl}" "$PWD"`,
  'exec "$@"',
].join("\n");
export const CLI_LOGIN_SCRIPT = `${LOGIN_PATH_SCRIPT}\nexec "$@"`;
export { LOGIN_WRAP_SCRIPT };

export function guestLoginArgv(argv, script = CLI_LOGIN_SCRIPT) {
  const selectShell = [
    'shell=$(getent passwd "$(id -u)" | cut -d: -f7)',
    'case "${shell##*/}" in',
    `fish) exec "$shell" -lc 'exec /bin/bash -c $argv[1] orch-cli $argv[2..-1]' "$@" ;;`,
    `bash|sh|dash|zsh|ksh) exec "$shell" -lc 'script=$1; shift; exec /bin/bash -c "$script" orch-cli "$@"' orch-login "$@" ;;`,
    '*) printf "Unsupported WSL login shell: %s\\n" "$shell" >&2; exit 126 ;;',
    'esac',
  ].join("\n");
  return ["/bin/sh", "-c", selectShell, "orch-login", script, ...argv];
}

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
    return /microsoft/i.test(opts.procVersion ?? fs.readFileSync("/proc/version", "utf8"));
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
  if (explicit) return wsl ? translateWslCli(explicit) : explicit;

  if (wsl) {
    const alt = env.PEBREL_CLI_NEBULA || env.NEBULA_CLI;
    if (alt) return translateWslCli(alt);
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

function translateWslCli(value) {
  if (!/^(?:[A-Za-z]:[\\/]|\\\\)/.test(value)) return value;
  const result = spawnSync("wslpath", ["-u", value], { encoding: "utf8", timeout: 1000 });
  return result.status === 0 && result.stdout.trim().startsWith("/") ? result.stdout.trim() : value;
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
export function wrapWslTabCommand(cmdArgv, { distro, cwd = process.cwd(), envVars = null, user = wslUser() } = {}) {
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
  if (user) argv.push("-u", user);
  if (!needsCwdArg) argv.push("--cd", targetCwd);
  argv.push("--exec", ...guestLoginArgv(needsCwdArg ? [targetCwd, ...execTarget] : execTarget, script));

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

const WSL_NODE_FIX = '. "$HOME/.nvm/nvm.sh" && nvm install 24 && nvm alias default 24';
const WSL_NODE_PROBE = `
${LOGIN_PATH_SCRIPT}
probe_node() {
  "$1" -e '
    if (process.platform !== "linux") process.exit(1);
    try { require("node:sqlite"); } catch { process.exit(1); }
    if (Number(process.versions.node.split(".")[0]) < ${NODE_MIN_MAJOR}) process.exit(1);
    console.log("PEBREL_WSL_NODE=" + JSON.stringify({ path: process.execPath, version: process.versions.node }));
  ' 2>/dev/null
}
current=$(command -v node || :)
if [ -n "$current" ] && probe_node "$current"; then exit 0; fi
for candidate in "$HOME"/.nvm/versions/node/v*/bin/node; do
  if [ -x "$candidate" ] && [ "$candidate" != "$current" ] && probe_node "$candidate"; then exit 0; fi
done
if [ -n "$current" ]; then
  "$current" -e 'console.log("PEBREL_WSL_NODE=" + JSON.stringify({ version: process.versions.node }))' 2>/dev/null
fi
`;

export function wslNodeFailure(code, distro, actual = null) {
  return {
    ok: false, code, distro, required: `>=${NODE_MIN_MAJOR}`, actual,
    message: `WSL ${distro || "来宾"} 需要 Linux Node ${NODE_MIN_MAJOR}+（含 node:sqlite）。请在该发行版内通过 nvm 安装或升级 Node，再重新启动团队。`,
    fix_command: WSL_NODE_FIX,
    install_url: "https://nodejs.org/en/download",
  };
}

export function localWslNodeError() {
  if (!isWsl()) return null;
  const old = nodeVersionError();
  if (old) return wslNodeFailure(old.code, wslDistro(), old.actual);
  try {
    if (process.getBuiltinModule("node:sqlite")) return null;
  } catch {}
  return wslNodeFailure("wsl_node_sqlite_unavailable", wslDistro(), process.versions.node);
}

export async function probeWslNode({ distro, user, run = execFileAsync }) {
  const args = ["-d", distro];
  if (user) args.push("-u", user);
  args.push("--exec", "bash", "-lc", WSL_NODE_PROBE);
  try {
    const { stdout } = await run("wsl.exe", args, { encoding: "utf8", timeout: 8000, windowsHide: true });
    const marker = "PEBREL_WSL_NODE=";
    const line = stdout.split(/\r?\n/).findLast((value) => value.startsWith(marker));
    if (!line) return wslNodeFailure("wsl_node_missing", distro);
    const result = JSON.parse(line.slice(marker.length));
    if (!nodeVersionOk(result.version)) return wslNodeFailure("node_version_unsupported", distro, result.version);
    if (!result.path?.startsWith("/")) return wslNodeFailure("wsl_node_sqlite_unavailable", distro, result.version);
    return { ok: true, path: result.path, version: result.version };
  } catch {
    return wslNodeFailure("wsl_node_preflight_failed", distro);
  }
}