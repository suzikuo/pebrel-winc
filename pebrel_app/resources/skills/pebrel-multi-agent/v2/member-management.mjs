import { dismissFromRoster, dismissedRosterIds, memberProtection } from "./local-overview.mjs";
import { samePaneBinding, snapshotPaneInfo } from "./runtime-pane-binding.mjs";

const memberError = (status, code) => Object.assign(new Error(code), { status, code });

// The daemon owns roster changes, live pane ownership and job requeueing.
export function createMemberManagement({ store, readTeam, writeTeam, approverId, probe, closePane,
  rpcSessions, root, reviewRoute, sendKeyToPane, reclaimMemberWorktree, onChange, emit }) {
  const dismissals = new Set();
  const explicitBindings = new Map();
  let revision = 0;
  const rosterMember = (team, id) => Array.isArray(team?.members) ? team.members.find((member) => member?.id === id) : null;

  for (const id of dismissedRosterIds(readTeam())) {
    if (id !== approverId() && !memberProtection(id, store.getMember(id))) store.removeMember(id);
  }

  async function verify(expected) {
    if (!Number.isSafeInteger(expected?.pane_id) || expected.pane_id <= 0 ||
        !Number.isSafeInteger(expected.window_id) || expected.window_id <= 0) throw memberError(503, "pane_unverifiable");
    const snapshot = await probe();
    const actual = snapshotPaneInfo(snapshot, { paneId: expected.pane_id, windowId: expected.window_id });
    if (actual.error) throw memberError(actual.status, actual.error);
    if (!samePaneBinding(expected, actual)) throw memberError(409, "stale_pebrel_instance");
    if (expected.cwd != null && (expected.cwd !== actual.cwd || actual.ssh_destination)) {
      throw memberError(409, "coordinator_pane_cwd_changed");
    }
    if (store.paneOwnership && !store.paneOwnership.observe(snapshot.result)) throw memberError(409, "stale_pebrel_instance");
    return actual;
  }

  async function bind(id, expected) {
    const actual = await verify(expected);
    const existing = store.getMember(id);
    const seed = rosterMember(readTeam(), id);
    if (memberProtection(id, existing, seed) === "approver_protected" || id === approverId()) {
      throw memberError(409, "approver_protected");
    }
    if (dismissals.has(id)) throw memberError(409, "member_control_in_progress");
    if (!existing && !seed) throw memberError(404, "member_not_found");
    if (samePaneBinding(existing, actual) && existing.state !== "offline") return { member: existing };
    const collision = store.listMembers().some((owner) => owner.id !== id && owner.pane_id === actual.pane_id &&
      (!owner.pebrel_generation || (owner.pebrel_generation === actual.pebrel_generation && owner.pebrel_process_id === actual.pebrel_process_id)));
    if (collision) throw memberError(409, "pane_already_bound");
    const { pane_id, window_id, pebrel_process_id, pebrel_generation } = actual;
    const member = store.upsertMember({
      ...(existing ? {} : seed), id, pane_id, window_id, pebrel_process_id, pebrel_generation,
      ...(id === "lead" || seed?.is_coordinator === true ? { is_coordinator: true } : {}),
      state: existing?.current_job_id ? "running" : "idle",
    }, { verifiedPane: true });
    explicitBindings.set(id, member);
    revision += 1;
    onChange();
    // An RPC failure is reported alongside the binding that already committed.
    if (rpcSessions?.wantsRpc(id)) {
      try { await rpcSessions.start(member, member.worktree || root, { previous: existing }); } catch (error) {
        return { member, warning: error.code || "rpc_session_start_failed" };
      }
    }
    return { member };
  }

  async function dismissMember(id, existing) {
    const team = readTeam();
    const seed = rosterMember(team, id);
    if (!existing && !seed) throw memberError(404, "member_not_found");
    const knownRpc = rpcSessions?.wantsRpc(id);
    if (seed) writeTeam(dismissFromRoster(team, id));
    if (knownRpc) {
      try { await rpcSessions.close(id, { knownRpc }); } catch {}
    }
    const pane_closed = await closeMemberPane(existing, { force: true });
    const warning = pane_closed === false ? "pane_close_failed" : undefined;
    explicitBindings.delete(id);
    revision += 1;
    const removed = store.removeMember(id);
    if (!removed.removed) emit("member.removed", "member", id, { member_id: id });
    return { ...removed, dismissed: true, pane_closed, warning };
  }

  async function closeMemberPane(member, { force }) {
    if (!closePane || !member?.pebrel_generation || member.pane_id == null || member.state === "offline") return null;
    try { await verify(member); } catch { return null; }
    if (!samePaneBinding(store.getMember(member.id), member)) return null;
    if (!force) {
      try { await sendKeyToPane(member.pane_id, member.window_id, "c"); } catch {}
      await new Promise((resolve) => setTimeout(resolve, 700));
      try { await verify(member); } catch (error) { return error.code === "pane_not_found" ? true : null; }
      if (!samePaneBinding(store.getMember(member.id), member)) return null;
    }
    let closed;
    try { closed = await closePane(member.pane_id, member.window_id, { force }); } catch { return false; }
    if (!force && closed?.ok) await new Promise((resolve) => setTimeout(resolve, 900));
    return Boolean(closed?.ok);
  }

  async function remove(id, { dismiss }) {
    if (dismissals.has(id)) throw memberError(409, "member_control_in_progress");
    const existing = store.getMember(id);
    const protectedSeat = memberProtection(id, existing, rosterMember(readTeam(), id)) || (id === approverId() ? "approver_protected" : null);
    if (protectedSeat) throw memberError(409, protectedSeat);
    dismissals.add(id);
    try {
      let released = null;
      if (!dismiss && existing?.worktree) released = await closeMemberPane(existing, { force: false });
      const result = dismiss ? await dismissMember(id, existing) : store.removeMember(id);
      let worktree = null;
      if (result.removed && existing?.worktree && (existing.pane_id == null || (dismiss ? result.pane_closed : released))) {
        try {
          worktree = await reclaimMemberWorktree(existing);
        } catch (error) {
          worktree = { removed: false, preserved: true, reason: "reclaim_error", error: String(error?.message || error).slice(0, 300) };
        }
      }
      const reviewer = reviewRoute();
      if (reviewer && result.removed && id !== reviewer) {
        const jobs = result.requeued_jobs;
        const rqNote = jobs.length ? `；已自动释放并重新入队任务: ${jobs.join(",")}` : "";
        let wtNote = "";
        if (worktree) {
          const patch = worktree.patch_backup ? `，补丁: ${worktree.patch_backup}` : "";
          wtNote = worktree.removed ? "；worktree 已安全回收" : `；worktree 已保留（${worktree.reason || "preserved"}${patch}）`;
        }
        store.sendMessage({
          thread_id: "general", from_id: "system", to_id: reviewer, kind: "system",
          body: `[团队变动] 移除成员 ${id} (${existing?.role || id})${rqNote}${wtNote}`,
        });
      }
      onChange();
      return { ...result, worktree };
    } finally { dismissals.delete(id); }
  }

  return {
    bind, remove, verify, isDismissing: (id) => dismissals.has(id),
    get revision() { return revision; },
    changed: (id) => { explicitBindings.delete(id); revision += 1; },
    isExplicit: (member) => samePaneBinding(member, explicitBindings.get(member.id)),
  };
}
