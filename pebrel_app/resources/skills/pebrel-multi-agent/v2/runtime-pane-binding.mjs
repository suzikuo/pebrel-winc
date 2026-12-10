export function samePaneBinding(a, b) {
  return Boolean(a?.pebrel_generation && a?.pebrel_process_id && a?.pane_id && b &&
    a.pebrel_generation === b.pebrel_generation && a.pebrel_process_id === b.pebrel_process_id &&
    a.pane_id === b.pane_id && a.window_id === b.window_id);
}

export function snapshotPaneInfo(snapshot, { paneId = null, windowId = null } = {}) {
  const result = snapshot?.ok ? snapshot.result : null;
  if (!Array.isArray(result?.windows) && !Array.isArray(result?.panes)) {
    return { error: "pane_unverifiable", status: 503 };
  }
  let candidates;
  if (Array.isArray(result.windows)) {
    let windows = result.windows;
    if (paneId == null) {
      if (windowId != null) windows = windows.filter((window) => Number(window.id) === windowId);
      else windows = windows.filter((window) => window.focused === true);
      if (!windows.length && windowId == null && result.windows.length === 1) windows = result.windows;
    }
    candidates = windows.flatMap((window) => (window.tabs || []).filter((tab) => paneId != null ||
      tab.active === true || (window.active_tab != null && tab.index === window.active_tab))
      .flatMap((tab) => (tab.panes || []).filter((pane) => paneId != null ||
        pane.active === true || (tab.focused_pane_id != null && Number(pane.id) === Number(tab.focused_pane_id)))
        .map((pane) => ({ ...pane, pane_id: Number(pane.id), window_id: Number(window.id) }))));
  } else {
    candidates = result.panes.filter((pane) => paneId != null || (pane.pane_active === true || pane.active === true) &&
      pane.tab_active !== false && (windowId == null || Number(pane.window_id) === windowId));
  }
  if (paneId != null) candidates = candidates.filter((pane) => Number(pane.pane_id) === paneId);
  if (!candidates.length) return { error: "pane_not_found", status: 404 };
  if (candidates.length !== 1) return { error: "pane_unverifiable", status: 503 };
  const pane = candidates[0];
  const exited = result.pane_lifecycles?.some((event) => event.event === "exited" &&
    Number(event.pane_id) === Number(pane.pane_id) && Number(event.window_id) === Number(pane.window_id));
  if (exited || pane.exited === true || pane.task_state === "exited") return { error: "pane_not_found", status: 404 };
  if (!Number.isSafeInteger(result.process_id) || result.process_id <= 0 ||
      typeof result.instance_generation !== "string" || !result.instance_generation ||
      !Number.isSafeInteger(Number(pane.pane_id)) || Number(pane.pane_id) <= 0 ||
      !Number.isSafeInteger(Number(pane.window_id)) || Number(pane.window_id) <= 0) {
    return { error: "pane_unverifiable", status: 503 };
  }
  if (windowId != null && Number(pane.window_id) !== windowId) return { error: "pane_window_conflict", status: 409 };
  return {
    pane_id: Number(pane.pane_id), window_id: Number(pane.window_id),
    pebrel_process_id: result.process_id, pebrel_generation: result.instance_generation,
    cwd: pane.cwd ?? null, ssh_destination: pane.ssh_destination ?? null, wsl_distro: pane.wsl_distro ?? null,
  };
}
