# Pebrel Winc 2.8.0

## English

### Added

- The native **Teams** panel is now a segmented view with **Overview / Jobs / Messages / Reports** tabs, so each concern has its own focused screen instead of one long scroll.
- A **job detail** view: pick any job in the pool to see its full brief, state, assignee and history without leaving the panel.
- **Native document tabs** for briefs and reports: `brief.md` and `report.md` open as regular editor tabs with syntax highlighting instead of a modal.
- Quick **`team.json` editing** directly from the Teams panel, so team membership and roles can be adjusted in place.
- One-click **restart of an offline member** from the native Teams panel: the member's pane is relaunched with the same profile and rejoins the team.
- **Multi-repo workspaces** via `roots[]`: a single team can span several repositories, and the Teams panel exposes **capsule switching** between them.
- Official core **skills are embedded in the binary** and shipped with the executable: they are installed on startup and synced safely, with user modifications automatically backed up to `.bak` before any overwrite.

### Changed

- **Launch Hub** is now an in-app background **tab** inside Pebrel instead of a detached external window: no stray black console, and the hub log stays visible in the tab.
- Removed the **big-screen** button; the in-app hub tab supersedes the separate app window.

## 简体中文

### 新增

- 原生 **Teams** 面板改为**分段视图**：**概览 / 任务 / 消息 / 报告** 四个标签，各司其职，不再挤在一屏长列表里。
- 新增**任务详情**：在任务池中选中任意任务，即可在面板内查看完整 Brief、状态、执行人和历史，无需跳转。
- Brief 与报告支持**原生文档 Tab 打开**：`brief.md`、`report.md` 以常规编辑器标签打开并带语法高亮，不再使用弹窗。
- 支持在 Teams 面板内**快捷编辑 `team.json`**，就地调整团队成员与角色。
- 原生 Teams 面板支持**离线成员单点重启**：以相同配置重新拉起该成员的 Pane 并重新入队。
- 通过 `roots[]` 支持**多仓工作区**：一个团队可横跨多个仓库，Teams 面板提供仓库间的**胶囊切换**。
- 官方核心 **Skill 内嵌于可执行文件**并随 exe 分发：启动时安装并安全同步，覆盖前自动将用户改动备份为 `.bak`。

### 变更

- **「启动 Hub」**改为 Pebrel 内的后台 **Tab**，不再弹出外部独立窗口：没有多余的黑窗，Hub 日志在 Tab 内可见。
- 移除**大屏**按钮，改由内置 Hub Tab 承担。

## Contributors

- [suzikuo](https://github.com/suzikuo)
