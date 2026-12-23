import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { promisify } from "node:util";
import { WSL_HOST_ENSURE_TIMEOUT_MS, guestLoginArgv, winToWslMount } from "./wsl-env.mjs";

const run = promisify(execFile);

export class WslHosts {
  #hosts = new Map();
  constructor({ registryFile, claimsDir, script, env = process.env, ensureTimeoutMs = WSL_HOST_ENSURE_TIMEOUT_MS }) {
    this.key = createHash("sha256").update(registryFile).digest("hex").slice(0, 16);
    this.script = process.platform === "win32" ? winToWslMount(script) : script;
    this.claimsDir = process.platform === "win32" ? winToWslMount(claimsDir) : claimsDir;
    this.env = env;
    this.ensureTimeoutMs = Number.isFinite(ensureTimeoutMs) && ensureTimeoutMs > 0
      ? ensureTimeoutMs
      : WSL_HOST_ENSURE_TIMEOUT_MS;
  }

  async #ensure(key, distro, user) {
    const prior = this.#hosts.get(key);
    if (prior) {
      if (user && prior.user && user !== prior.user) throw new Error("wsl_host_user_conflict");
      const host = await prior.ready;
      if (user && host.user !== user) throw new Error("wsl_host_user_conflict");
      return host;
    }
    const current = { user, ready: this.#discover(distro, user) };
    this.#hosts.set(key, current);
    try { return await current.ready; }
    catch (error) {
      if (this.#hosts.get(key) === current) this.#hosts.delete(key);
      throw error;
    }
  }

  async #discover(distro, user) {
    if (!this.script || !this.claimsDir || !distro) throw new Error("invalid_wsl_host_target");
    const command = ["node", "--disable-warning=ExperimentalWarning", this.script, "ensure", this.key, this.claimsDir];
    const login = guestLoginArgv(command);
    let result;
    try {
      if (process.platform === "win32") {
        const args = ["-d", distro];
        if (user) args.push("-u", user);
        const wslenv = new Set((this.env.WSLENV ?? "").split(":").filter(Boolean));
        for (const item of ["PEBREL_CLI/p", "PEBREL_RUNTIME_ENDPOINT"]) wslenv.add(item);
        result = await run("wsl.exe", [...args, "--exec", ...login], {
          timeout: this.ensureTimeoutMs, windowsHide: true, env: { ...this.env, WSLENV: [...wslenv].join(":") },
        });
      } else {
        if (distro.toLowerCase() !== this.env.WSL_DISTRO_NAME?.toLowerCase()) throw new Error("wsl_distro_unavailable");
        result = await run(login[0], login.slice(1), { timeout: this.ensureTimeoutMs, env: this.env });
      }
    } catch (error) {
      if (error?.code === "ETIMEDOUT" || (error?.killed && error?.signal === "SIGTERM")) {
        throw new Error("wsl_host_start_timeout", { cause: error });
      }
      throw error;
    }
    const marker = "ORCH_WSL_HOST=";
    const line = result.stdout.split(/\r?\n/).findLast((value) => value.startsWith(marker));
    if (!line) throw new Error("wsl_host_registration_missing");
    const host = JSON.parse(line.slice(marker.length));
    if (!/^http:\/\/127\.0\.0\.1:\d+$/.test(host.url) || !/^[a-f0-9]{48}$/.test(host.token)) throw new Error("invalid_wsl_host_registration");
    if (user && host.user !== user) throw new Error("wsl_host_user_conflict");
    if (process.platform === "win32") {
      // Guest readiness precedes the Windows localhost forwarder's port setup.
      const deadline = Date.now() + 4000;
      do {
        const health = await fetch(`${host.url}/host`, {
          headers: { Authorization: `Bearer ${host.token}` }, signal: AbortSignal.timeout(450),
        }).catch(() => null);
        if (health?.ok) return host;
        await new Promise((resolve) => setTimeout(resolve, 100));
      } while (Date.now() < deadline);
      throw new Error("wsl_host_unreachable");
    }
    return host;
  }

  async command(project, action, body) {
    const { distro, user } = project.wsl;
    const key = distro.toLowerCase();
    for (let attempt = 0; attempt < 2; attempt++) {
      const host = await this.#ensure(key, distro, user);
      let response;
      try {
        response = await fetch(`${host.url}/host/${action}`, {
          method: "POST",
          headers: { Authorization: `Bearer ${host.token}`, "Content-Type": "application/json" },
          body: JSON.stringify(body), signal: AbortSignal.timeout(7000),
        });
      } catch (error) {
        const record = this.#hosts.get(key);
        if (record && await record.ready === host) this.#hosts.delete(key);
        if (attempt === 1) throw new Error("wsl_host_unreachable", { cause: error });
        continue;
      }
      const data = await response.json();
      if (!response.ok || !data.ok) throw Object.assign(new Error(data.error), { status: response.status });
      return data;
    }
  }

  mount(project) {
    const { linux_root: root, linux_bus: bus = `${root}/.agent-bus` } = project.wsl;
    return this.command(project, "mount", { id: project.id, root, bus, group: project.group });
  }

  unmount(project) { return this.command(project, "unmount", { id: project.id }); }
}
