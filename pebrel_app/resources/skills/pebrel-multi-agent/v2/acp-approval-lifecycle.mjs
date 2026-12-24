export function ensureAcpApprovalSchema(db) {
  const approvalCols = db.prepare("PRAGMA table_info(approvals)").all();
  if (!approvalCols.some(column => column.name === "delivery_state")) {
    db.exec("ALTER TABLE approvals ADD COLUMN delivery_state TEXT");
  }
  db.exec(`CREATE INDEX IF NOT EXISTS idx_acp_approval_archive ON approvals(substr(fingerprint, 18))
    WHERE source = 'acp' AND delivery_state IN ('dismissed', 'converged')`);
}

export function createAcpApprovalLifecycle({ store, activity, auditApprovalDecision, auditAcpEvent, rpcSessions,
  acpPermissions, acpApprovalBindings, acpKeyFromFingerprint, acpPermissionKey, handleAcpPermission, acpErrorText, acpTouch }) {
  function acpRecoveryActions(state, row = null) {
    if (!state?.memberId) return [];
    const base = {
      session_id: state.sessionId,
      permission_id: state.permissionId,
      ...(state.approvalId ? { approval_id: state.approvalId } : {}),
      ...(row?.id ? { approval_id: row.id } : {}),
    };
    const actions = [
      {
        action: "recover",
        method: "POST",
        path: `/members/${encodeURIComponent(state.memberId)}/permissions/recover`,
        label_zh: "重试恢复：保留工作区与任务归属并投递原权限请求",
        body: base,
      },
    ];
    if (row?.id) {
      actions.push({
        action: "recover_approval",
        method: "POST",
        path: `/approvals/${encodeURIComponent(row.id)}/recover`,
        label_zh: "重试此审批的投递",
        body: {},
      });
      if (row.status === "pending") {
        actions.push({
          action: "allow",
          method: "POST",
          path: `/approvals/${encodeURIComponent(row.id)}/decide`,
          label_zh: "允许并投递原请求",
          body: { status: "allowed" },
        });
        actions.push({
          action: "deny",
          method: "POST",
          path: `/approvals/${encodeURIComponent(row.id)}/decide`,
          label_zh: "拒绝并投递原请求",
          body: { status: "denied" },
        });
      }
    }
    actions.push({
      action: "cancel_permission",
      method: "POST",
      path: `/members/${encodeURIComponent(state.memberId)}/permissions/recover`,
      label_zh: "取消该权限请求（保留工作区与任务归属）",
      body: { ...base, status: "dismissed", reason: "permission_cancelled_by_recovery" },
    });
    return actions;
  }

  function acpStateForRow(row) {
    if (!row || row.source !== "acp") return null;
    const bound = acpApprovalBindings.get(row.id);
    if (bound) return bound;
    const key = acpKeyFromFingerprint(row.fingerprint);
    return key ? acpPermissions.get(key) ?? null : null;
  }

  function acpDeliveryView(row, explicitState = null) {
    const state = explicitState || acpStateForRow(row);
    if (!row && !state) return null;
    if (["converged", "dismissed", "delivered"].includes(row?.delivery_state)) {
      return { state: row.delivery_state, status: row.status, bound: Boolean(state),
        delivered: row.delivery_state === "delivered", error: null, recovery_actions: [] };
    }
    if (!state) {
      if (row?.source !== "acp") {
        return { state: "not_applicable", bound: false, delivered: false, error: null, reason_zh: null, recovery_actions: [] };
      }
      return {
        state: row.status === "pending" ? "awaiting_binding" : "no_delivery_target",
        bound: false,
        delivered: false,
        decision: row.status === "allowed" ? "allow" : row.status === "pending" ? null : "deny",
        status: row.status,
        attempts: 0,
        bind_attempts: 0,
        error: null,
        reason_zh: row.status === "pending" ? "审批请求尚未关联到工位权限请求" : null,
        recovery_actions: row.member_id ? [{
          action: "recover_approval",
          method: "POST",
          path: `/approvals/${encodeURIComponent(row.id)}/recover`,
          label_zh: "恢复并投递此审批",
          body: {},
        }] : [],
      };
    }
    let deliveryState = "awaiting_decision";
    let reasonZh = null;
    let error = null;
    if (state.evaluationError) {
      deliveryState = "evaluation_failed";
      error = state.evaluationError;
      reasonZh = `权限评估异常，审批卡片未能建立：${error}`;
    } else if (state.bindingError) {
      deliveryState = "bind_failed";
      error = state.bindingError;
      reasonZh = `审批卡片无法关联原权限请求：${error}`;
    } else if (state.delivery?.state === "failed") {
      deliveryState = "delivery_failed";
      error = state.delivery.error || state.lastError;
      reasonZh = `权限决定未能交付原请求：${error}`;
    } else if (state.delivery?.state === "delivered") {
      deliveryState = "delivered";
    } else if (state.converged || state.delivery?.state === "gone") {
      deliveryState = "converged";
      reasonZh = "原权限请求或会话已结束，决定无需再交付";
    } else if (state.decision) {
      deliveryState = "delivering";
    } else if (state.approvalId && state.bound) {
      deliveryState = "awaiting_decision";
    } else if (state.approvalId) {
      deliveryState = "awaiting_binding";
      reasonZh = "审批卡片已建立，等待关联原权限请求";
    } else if (!state.approvalId && !state.phase?.startsWith("evaluation")) {
      deliveryState = "unmanaged";
      reasonZh = "等待中的权限请求尚未建立审批卡片";
    } else {
      deliveryState = "evaluating";
    }
    const blocked = ["evaluation_failed", "bind_failed", "delivery_failed", "awaiting_binding", "unmanaged"].includes(deliveryState)
      || Boolean(row?.status === "pending" && state.approvalId && !state.bound && !state.bindingError);
    return {
      state: deliveryState,
      bound: Boolean(state.bound),
      delivered: state.delivery?.state === "delivered",
      decision: state.decision || null,
      status: state.status || null,
      attempts: state.delivery?.attempts ?? 0,
      bind_attempts: state.bindingAttempts ?? 0,
      error,
      last_error: error,
      reason_zh: reasonZh,
      updated_at: state.updatedAt ?? null,
      recovery_actions: blocked ? acpRecoveryActions(state, row) : [],
    };
  }

  function dismissAcpApprovalRow(approvalId, { reason = "acp_session_ended", actor = "daemon:auto-clear", trigger = "reconcile", status = "dismissed", manual = false } = {}) {
    if (!approvalId) return null;
    try {
      const changed = store.decideApprovalIfPending(approvalId, { status, decided_by: actor, reason });
      let row = changed?.row || store.db.prepare("SELECT * FROM approvals WHERE id = ?").get(String(approvalId)) || null;
      const archived = row?.source === "acp" && store.db.prepare(`UPDATE approvals
        SET delivery_state = ? WHERE id = ? AND COALESCE(delivery_state, '') NOT IN ('converged', 'dismissed', 'delivered')`)
        .run(manual ? "dismissed" : "converged", row.id).changes > 0;
      if (archived) row = store.db.prepare("SELECT * FROM approvals WHERE id = ?").get(row.id);
      if (row) activity.clear(`approval:${row.id}`);
      if ((changed?.ok || archived) && row) {
        auditApprovalDecision({
          actor,
          action: manual ? "approval_dismissed" : "approval_auto_dismiss",
          target: row.member_id || "",
          member_id: row.member_id,
          pane_id: row.pane_id,
          kind: row.kind,
          command: row.command,
          target_path: row.target_path,
          decision: row.status,
          rule: row.redline_id || "",
          layer: "L0-auto-clear",
          risk: row.risk || "medium",
          source: row.source || "acp",
          detail: `approval=${approvalId} reason=${reason} trigger=${trigger}`,
        });
      }
      return row;
    } catch {
      return null;
    }
  }

  function reconcileAcpPermissions(panesMap) {
    if (!rpcSessions || !panesMap) return;
    const reliable = rpcSessions.sessionListOk !== false;
    const pending = new Map();
    for (const pane of panesMap.values()) {
      if (!pane?.rpc_session) continue;
      for (const perm of pane.rpc_pending_permissions ?? []) {
        const key = acpPermissionKey(pane.rpc_session, perm.id);
        pending.set(key, { pane, perm });
        void handleAcpPermission(pane, perm).catch((error) => {
          const state = acpPermissions.get(key);
          if (state) {
            state.lastError = acpErrorText(error);
            acpTouch(state);
          }
        });
      }
    }
    if (!reliable) return;
    const liveSessions = new Set([...panesMap.values()].filter(pane => !pane.exited).map(pane => pane.rpc_session));
    const gone = [];
    for (const [key, state] of [...acpPermissions.entries()]) {
      if (pending.has(key)) continue;
      gone.push([key, state]);
      acpPermissions.delete(key);
      if (state.approvalId) acpApprovalBindings.delete(state.approvalId);
    }
    for (const [approvalId, state] of [...acpApprovalBindings.entries()]) {
      if (!acpPermissions.has(state.key)) acpApprovalBindings.delete(approvalId);
    }
    for (const [key, state] of gone) {
      if (state.approvalId) {
        const row = dismissAcpApprovalRow(state.approvalId, {
          reason: "acp_session_ended",
          actor: "daemon:auto-clear",
          trigger: state.delivery?.state === "failed" ? "session_ended_after_delivery_failure" : "session_ended",
        });
        if (!row || row.status !== "dismissed") {
          if (state.delivery?.state === "failed" || state.bindingError || state.evaluationError) {
            auditAcpEvent("acp_permission_converged", state, "converged", `approval=${state.approvalId} reason=acp_session_ended error=${state.delivery?.error || state.bindingError || state.evaluationError}`);
          }
        }
      } else if (state.lastError || state.evaluationError) {
        auditAcpEvent("acp_permission_converged", state, "converged", `key=${key} reason=acp_session_ended error=${state.lastError || state.evaluationError}`);
      }
    }
    const undelivered = store.db.prepare(`SELECT * FROM approvals WHERE source = 'acp'
      AND (delivery_state IS NULL OR delivery_state = 'failed')`).all();
    for (const row of undelivered) {
      const key = acpKeyFromFingerprint(row.fingerprint);
      if (!key) continue;
      if (pending.has(key) || acpPermissions.has(key)) continue;
      if (row.status !== "pending" && liveSessions.has(key.slice(0, key.indexOf(":")))) continue;
      const bound = acpApprovalBindings.get(row.id);
      if (bound) acpApprovalBindings.delete(row.id);
      dismissAcpApprovalRow(row.id, {
        reason: "acp_session_ended",
        actor: "daemon:auto-clear",
        trigger: "reconcile_missing_permission",
      });
    }
  }

  function dismissMemberAcpApprovals(memberId, reason, { sessionId = null, trigger = null } = {}) {
    let dismissed = 0;
    for (const [key, state] of [...acpPermissions.entries()]) {
      if (state.memberId !== memberId) continue;
      if (sessionId && state.sessionId !== sessionId) continue;
      acpPermissions.delete(key);
      if (state.approvalId) {
        acpApprovalBindings.delete(state.approvalId);
        const row = dismissAcpApprovalRow(state.approvalId, { reason, trigger: trigger || reason });
        if (row?.status === "dismissed") dismissed += 1;
      } else if (state.lastError || state.evaluationError) {
        auditAcpEvent("acp_permission_converged", state, "converged", `reason=${reason}`);
      }
    }
    const approvals = store.db.prepare(`SELECT * FROM approvals WHERE source = 'acp' AND member_id = ?
      AND COALESCE(delivery_state, '') NOT IN ('delivered', 'dismissed', 'converged')`).all(memberId);
    for (const row of approvals) {
      const key = acpKeyFromFingerprint(row.fingerprint);
      if (sessionId && key && !key.startsWith(`${sessionId}:`)) continue;
      if (acpApprovalBindings.has(row.id)) continue;
      const changed = dismissAcpApprovalRow(row.id, { reason, trigger: trigger || reason });
      if (changed?.status === "dismissed") dismissed += 1;
    }
    return dismissed;
  }

  return { acpRecoveryActions, acpStateForRow, acpDeliveryView, dismissAcpApprovalRow,
    reconcileAcpPermissions, dismissMemberAcpApprovals };
}
