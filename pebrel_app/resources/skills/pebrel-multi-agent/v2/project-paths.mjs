import os from "node:os";
import path from "node:path";

const WSL_UNC_RE = /^[\\/]{2}(?:wsl\.localhost|wsl\$)[\\/]([^\\/]+)(?:[\\/](.*))?$/i;

function expandHomePath(raw) {
  const s = String(raw ?? "").trim();
  if (s === "~") return os.homedir();
  if (s.startsWith("~/") || s.startsWith("~\\")) return path.join(os.homedir(), s.slice(2));
  return s;
}

// `\\wsl.localhost\Ubuntu\home\me` / `\\wsl$\Ubuntu\home\me` -> { distro, guest: "/home/me" }
export function parseWslUncPath(raw) {
  const m = WSL_UNC_RE.exec(String(raw ?? "").trim());
  if (!m) return null;
  const distro = String(m[1]);
  let guest = String(m[2] ?? "").replace(/\\/g, "/");
  guest = `/${guest}`.replace(/\/+/g, "/");
  if (guest.length > 1 && guest.endsWith("/")) guest = guest.replace(/\/+$/, "");
  return { distro, guest };
}

export function pathSignature(raw) {
  const input = expandHomePath(raw);
  if (!input) return null;
  const wsl = parseWslUncPath(input);
  if (wsl) {
    // distro is case-insensitive; the Linux canonical path keeps its case (§3.5).
    const distro = String(wsl.distro).toLowerCase();
    const guest = path.posix.normalize(wsl.guest).replace(/\/+$/, "") || "/";
    return { kind: "wsl", canonical: guest, wslKey: `wsl:${distro}:${guest}`, wslDistro: distro };
  }
  if (/^[\\/]{2}[^\\/]+[\\/][^\\/]+/.test(input)) {
    const canonical = path.win32.normalize(input).replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
    return { kind: "win", canonical, wslKey: null, wslDistro: null };
  }
  let s = input.replace(/\\/g, "/").replace(/\/{2,}/g, "/");
  const drive = /^([a-zA-Z]):(?:\/|$)/.exec(s);
  if (drive) {
    const rest = s.slice(2);
    s = path.win32.normalize(`${drive[1].toLowerCase()}:${rest.startsWith("/") ? rest : `/${rest}`}`).replace(/\\/g, "/");
    if (s.length > 3) s = s.replace(/\/+$/, "");
    // Windows drive-letter paths compare case-insensitively.
    s = s.toLowerCase();
    return { kind: "win", canonical: s, wslKey: null, wslDistro: null };
  }
  if (s.startsWith("/")) s = path.posix.normalize(s);
  if (s.length > 1) s = s.replace(/\/+$/, "");
  if (!s) s = "/";
  // A bare POSIX absolute path is "posix" (no distro context); anything else is win-ish.
  return { kind: s.startsWith("/") ? "posix" : "win", canonical: s, wslKey: null, wslDistro: null };
}

export function normalizePathForMatch(p) {
  const sig = pathSignature(p);
  return sig ? sig.canonical : "";
}

export function wslPathKey(p) {
  const sig = pathSignature(p);
  return sig?.wslKey ?? null;
}
