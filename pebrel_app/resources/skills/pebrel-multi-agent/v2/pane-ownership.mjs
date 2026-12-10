import fs from "node:fs";
import path from "node:path";
import { createHash, randomUUID } from "node:crypto";

function bindingError(code) {
  return Object.assign(new Error(code), { code, status: 409 });
}

// Shared by project stores mounted in the same control plane. Each binding is
// committed synchronously with its owning member, so another project cannot
// acquire the pane between validation and commit.
export class PaneOwnership {
  #projects = new Set();
  #instance = null;
  #retiredGenerations = new Set();
  #online = false;

  constructor(claimsDir = null) {
    this.claimsDir = claimsDir;
    if (claimsDir) fs.mkdirSync(claimsDir, { recursive: true, mode: 0o700 });
  }

  attach(store, id) {
    this.#projects.add(store);
    store.paneOwnership = this;
    store.paneProjectId = id;
    const previous = new Map(store.listMembers().map((member) => [member.id, member]));
    const unsubscribe = store.onEvent(({ kind, entity_id, payload }) => {
      if (kind !== "member.updated" && kind !== "member.removed") return;
      const old = previous.get(entity_id);
      const next = kind === "member.updated" ? payload : null;
      if (old?.pane_id != null && (old.pane_id !== next?.pane_id || old.pebrel_generation !== next?.pebrel_generation)) {
        this.release(store, old);
      }
      if (next) previous.set(entity_id, next);
      else previous.delete(entity_id);
    });
    if (this.#instance) this.#invalidate(store);
    return () => {
      store.paneOwnership = null;
      unsubscribe();
      this.#projects.delete(store);
    };
  }

  offline() {
    this.#online = false;
  }

  observe({ process_id, instance_generation } = {}) {
    if (!Number.isSafeInteger(process_id) || process_id <= 0 || !instance_generation || this.#retiredGenerations.has(instance_generation)) return false;
    if (this.#instance?.instance_generation === instance_generation && this.#instance.process_id !== process_id) return false;
    this.#online = true;
    if (this.#matches({ pebrel_process_id: process_id, pebrel_generation: instance_generation })) return true;
    if (this.#instance) this.#retiredGenerations.add(this.#instance.instance_generation);
    this.#instance = { process_id, instance_generation };
    for (const store of this.#projects) this.#invalidate(store);
    return true;
  }

  #matches(member) {
    return this.#instance && member.pebrel_process_id === this.#instance.process_id
      && member.pebrel_generation === this.#instance.instance_generation;
  }

  #invalidate(store) {
    for (const member of store.listMembers()) {
      if (member.pane_id == null || this.#matches(member)) continue;
      store.upsertMember({ id: member.id, pane_id: null, window_id: null, state: "offline" });
    }
  }

  #claimFile(member) {
    if (!this.claimsDir || !member.pebrel_generation) return null;
    const generation = createHash("sha256").update(member.pebrel_generation).digest("hex");
    return path.join(this.claimsDir, `${generation}-${member.pebrel_process_id}-${member.pane_id}.json`);
  }

  #owner(store, member) { return JSON.stringify([store.paneProjectId, member.id]); }

  release(store, member) {
    const file = this.#claimFile(member);
    if (!file) return;
    try {
      if (fs.readFileSync(file, "utf8") === this.#owner(store, member)) fs.unlinkSync(file);
    } catch (error) { if (error.code !== "ENOENT") throw error; }
  }

  #claim(store, member) {
    const file = this.#claimFile(member);
    if (!file) return false;
    const owner = this.#owner(store, member);
    const temp = `${file}.${randomUUID()}`;
    fs.writeFileSync(temp, owner, { flag: "wx", mode: 0o600 });
    try {
      fs.linkSync(temp, file);
      return true;
    } catch (error) {
      if (error.code !== "EEXIST") throw error;
      if (fs.readFileSync(file, "utf8") !== owner) throw bindingError("pane_already_bound");
      return false;
    } finally { fs.rmSync(temp, { force: true }); }
  }

  authorize(store, member, expected) {
    if (!this.#online || !this.#instance) throw bindingError("pebrel_instance_unavailable");
    if (expected && !this.#matches(expected)) throw bindingError("stale_pebrel_instance");
    if (!Number.isSafeInteger(member.pane_id) || member.pane_id <= 0) throw bindingError("invalid_pane_id");
    for (const project of this.#projects) {
      const collision = project.listMembers().some((owner) => owner.pane_id === member.pane_id && this.#matches(owner)
        && (project !== store || owner.id !== member.id));
      if (collision) throw bindingError("pane_already_bound");
    }
    const binding = { ...member,
      pebrel_process_id: this.#instance.process_id,
      pebrel_generation: this.#instance.instance_generation,
    };
    return { ...binding, acquired: this.#claim(store, binding) };
  }
}
