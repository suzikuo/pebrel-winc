# Pebrel Winc 2.7.1

## English

### Added

- The native **Teams** panel now follows the directory of the currently active panel with zero polling: it resolves the project on demand (a single `POST /api/projects/resolve`) only when the working directory changes, never on a timer. Removed projects are protected by a tombstone so they are not resurrected by a stale resolve.
- One-click **start/stop team**: it reuses the currently focused pane as the CEO and the current tab group as the team group (`spawn_coordinator=false`), and guards against re-entry while an operation is still in flight.
- One-click **launch Hub** from the offline empty state.
- One-click **big-screen window** on a secondary display using Edge/Chrome `--app`; the Web top bar exposes the same action through a **Big screen** button.
- Daemon self-registration on startup (`hub.json` + `hub-token`), plus the new `/api/projects/resolve` and `/api/hub/app-window` endpoints. Approvers register automatically, and bare-shell panes are now detected as offline.
- 21 new Teams strings across 11 languages.

### Improved

- Aligned the task panel with the Web UI: global pending approvals are pinned to the top with one-click approve/deny, the job pool is split into three zones (running `assigned` pinned with a `{count} pending claim` badge, a backlog pool, and history grouped by `run_id` and collapsed by default), the latest 6 messages are shown, members that go `offline` are marked in red, and clicking a member focuses its pane.

## 简体中文

### 新增

- 原生 **Teams** 右侧栏现在以零轮询方式跟随当前活跃 Panel 所在目录：仅在工作目录变化时按需解析项目（单次 `POST /api/projects/resolve`），不做任何定时扫描；被移除的项目设有墓碑保护，不会被过期解析复活。
- 一键**启停团队**：自动复用当前聚焦的 Pane 作为 CEO、当前 Tab 分组作为团队分组（`spawn_coordinator=false`），并在操作进行中防止重入。
- 离线空态下可一键**启动 Hub**。
- 可一键在副屏以 Edge/Chrome `--app` 方式弹出**独立大屏窗口**；Web 顶部同步提供「大屏」按钮。
- daemon 启动时自报备注册（`hub.json` + `hub-token`），新增 `/api/projects/resolve` 与 `/api/hub/app-window` 端点。审批员自动注册，bare-shell 窗格可被判定为掉线。
- 11 种语言新增 21 条 Teams 文案。

### 改进

- 任务面板与 Web 对齐：全局待审批置顶并支持一键放行/拒绝，任务池拆为三区（执行中的 `assigned` 置顶并显示 `{count} 待签收`、待办池、按 `run_id` 分组且默认折叠的历史），展示最近 6 条消息，`offline` 成员以红色掉线标识标出，点击成员即聚焦对应 Pane。

## Contributors

- [suzikuo](https://github.com/suzikuo)
