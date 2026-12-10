import fs from "node:fs";

export const APPROVER_PANE_ACTIONS = new Set(["open", "close", "park"]);

export function conptyPayload(mode, {
  state = "unavailable", paneId = null, runtime = false, canLaunch = runtime, canDispose = runtime, error = null,
} = {}) {
  const busy = state === "opening" || state === "closing";
  const required = mode === "smart";
  return {
    state,
    required,
    pane_id: paneId,
    runtime_available: runtime,
    can_open: canLaunch && !busy && required && paneId == null,
    can_close: canDispose && !busy && paneId != null,
    error,
  };
}

export function readApproverDocument(file) {
  try {
    const cfg = JSON.parse(fs.readFileSync(file, "utf8").replace(/^\uFEFF/, ""));
    if (!cfg || typeof cfg !== "object" || Array.isArray(cfg)) throw new Error("Invalid approver.json");
    return cfg;
  } catch (err) {
    if (err.code === "ENOENT") return {};
    throw err;
  }
}

export function approverPaneIdentity(snapshot, paneId, windowId) {
  if (!snapshot?.instance_generation || !Number.isSafeInteger(snapshot.process_id)) return null;
  return { pane_id: paneId, window_id: windowId, process_id: snapshot.process_id, instance_generation: snapshot.instance_generation };
}

export function findApproverPane(snapshot, target) {
  if (snapshot.instance_generation !== target.instance_generation || snapshot.process_id !== target.process_id) return null;
  const window = snapshot.windows.find((win) => win.id === target.window_id);
  const pane = window?.tabs.flatMap((tab) => tab.panes).find((row) => row.id === target.pane_id);
  const exited = snapshot.pane_lifecycles?.some((row) => row.pane_id === target.pane_id && row.window_id === target.window_id && row.event === "exited");
  return pane && !pane.exited && !exited ? pane : null;
}

export class ApproverConpty {
  constructor({ enabled, configPath, write, getMode, runtime, launch, close, recoverLegacy, onBinding, onChange }) {
    Object.assign(this, { enabled, configPath, write, getMode, runtime, launch, close, onBinding, onChange });
    this.queue = Promise.resolve();
    this.available = false;
    this.phase = null;
    this.error = null;
    this.verified = false;
    try {
      const cfg = readApproverDocument(configPath);
      const id = Number(cfg.conpty_pane_id);
      const identity = cfg.conpty_pane_identity;
      this.paneId = Number.isSafeInteger(id) && id > 0 ? id : null;
      this.target = this.paneId == null ? null : identity?.pane_id === id ? identity : recoverLegacy(id);
      this.suppressed = cfg.conpty_auto_disabled === true;
    } catch {
      this.error = "approver_config_unreadable";
    }
  }

  payload() {
    const state = this.phase || (this.error ? "failed" : !this.available ? "unavailable" : this.verified ? "open" : "closed");
    return conptyPayload(this.getMode(), {
      state, paneId: this.paneId ?? null, runtime: this.available, error: this.error,
      canLaunch: this.available && this.capabilities?.launch === true,
      canDispose: this.available && this.capabilities?.close === true && Boolean(this.target),
    });
  }

  publish() {
    const value = this.payload();
    const encoded = JSON.stringify(value);
    if (encoded === this.lastPublished) return;
    this.lastPublished = encoded;
    this.onChange(value);
  }

  serialize(operation) {
    const work = this.queue.then(operation);
    this.queue = work.catch(() => {});
    return work;
  }

  refresh() {
    if (!this.enabled || this.refreshing) return this.refreshing;
    this.refreshing = this.serialize(async () => {
      const connection = await this.probe();
      await this.maybeAutoOpen(connection);
    }).catch(() => {
      this.error = "approver_state_write_failed";
      this.publish();
    }).finally(() => { this.refreshing = null; });
    return this.refreshing;
  }

  async probe() {
    const connection = this.enabled ? await this.runtime() : null;
    this.available = Boolean(connection);
    this.capabilities = connection?.capabilities;
    if (connection) {
      if (this.paneId != null && (!this.target || !findApproverPane(connection.snapshot, this.target))) {
        this.verified = false;
        this.persist(null, true);
        this.error = null;
      } else if (this.target) {
        if (this.pendingGuardSpec) {
          this.persist(this.target, false, this.pendingGuardSpec);
          this.error = null;
        } else {
          this.onBinding(this.target);
          this.verified = true;
        }
      }
    }
    this.publish();
    return connection;
  }

  persist(target, suppressed, guardSpec = null) {
    const cfg = readApproverDocument(this.configPath);
    this.write(this.configPath, JSON.stringify({
      ...cfg,
      ...(guardSpec ? { guard_spec: guardSpec } : {}),
      conpty_pane_id: target?.pane_id ?? null,
      conpty_pane_identity: target,
      conpty_auto_disabled: suppressed,
    }, null, 2));
    this.target = target;
    this.paneId = target?.pane_id ?? null;
    this.suppressed = suppressed;
    this.onBinding(target);
    this.pendingGuardSpec = null;
    this.verified = Boolean(target);
  }

  start(autoOpen) {
    return this.serialize(async () => {
      this.autoOpenPending = autoOpen && this.getMode() === "smart" && this.paneId == null;
      if (this.paneId == null) this.onBinding(null);
      await this.maybeAutoOpen(await this.probe());
    }).catch(() => {
      this.error = "approver_state_write_failed";
      this.publish();
    });
  }

  async maybeAutoOpen(connection) {
    if (!connection?.capabilities.launch || !this.autoOpenPending) return;
    this.autoOpenPending = false;
    if (!this.suppressed && !this.error && this.getMode() === "smart") await this.change("open");
  }

  acceptsJudgment(paneId) {
    return this.available && this.verified && !this.phase && paneId === this.paneId;
  }

  async change(action) {
    if (action === "open" && this.getMode() !== "smart") return this.failure(409, "approver_conpty_mode_unsupported");
    this.autoOpenPending = false;
    if (action === "close" && this.paneId == null) {
      try {
        if (!this.suppressed) this.persist(null, true);
        this.error = null;
        this.publish();
        return { action: "none", pane_id: null };
      } catch {
        return this.failure(502, "approver_state_write_failed");
      }
    }
    this.phase = action === "open" ? "opening" : "closing";
    this.error = null;
    this.publish();
    try {
      const connection = await this.probe();
      if (!connection) return this.failure(503, "approver_runtime_unavailable");
      if (action === "open") {
        if (this.verified) return { action: "kept", pane_id: this.paneId };
        if (!connection.capabilities.launch) return this.failure(503, "approver_conpty_open_unsupported");
        readApproverDocument(this.configPath);
        const launched = await this.launch(connection);
        if (!launched) return this.failure(502, "approver_conpty_open_failed");
        // Keep the verified target traceable in memory even if persisting it fails.
        this.target = launched.target;
        this.paneId = launched.target.pane_id;
        this.pendingGuardSpec = launched.guardSpec;
        this.persist(launched.target, false, launched.guardSpec);
        return { action: "opened", pane_id: this.paneId };
      }
      if (!this.target) return { action: "none", pane_id: null };
      if (!connection.capabilities.close) return this.failure(503, "approver_conpty_close_unsupported");
      const target = this.target;
      if (!await this.close(connection, target)) return this.failure(502, "approver_conpty_close_failed");
      this.verified = false;
      this.persist(null, true);
      return { action: "closed", pane_id: target.pane_id, window_id: target.window_id };
    } catch {
      return this.failure(502, "approver_state_write_failed");
    } finally {
      this.phase = null;
      this.publish();
    }
  }

  failure(status, error) {
    if (status >= 500) {
      this.error = error;
      this.publish();
    }
    return { action: "failed", pane_id: this.paneId ?? null, status, error };
  }
}
