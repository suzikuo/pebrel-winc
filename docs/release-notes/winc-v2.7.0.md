# Pebrel Winc 2.7.0

## English

### Added

- Added a native **Teams** panel to the right sidebar that talks directly to a local `orch-hub`. It discovers `~/.pebrel-orch/hub.json` (loopback only, with a `http://127.0.0.1:4318` fallback), lists projects with their pending approvals, members and current jobs, lets you approve or deny requests in place, and focuses the matching terminal pane when a member is clicked. Polling runs only while the Teams tab is open, every request is bounded by a 2 s timeout, and failures keep the last good snapshot instead of clearing the view.
- Added a built-in **Skills** management page to Settings. It scans `~/.agents/skills` plus `.claude/skills` and `.codex/skills` when those CLIs are present, reads each `SKILL.md` frontmatter for its name and description, opens the `SKILL.md` or its folder directly in the editor, and syncs a skill into another CLI's root. Sync writes a sha2 fingerprint marker and backs up an unmanaged target under `<root>/.pebrel-backups` before overwriting.

### Improved

- Kept the release free of new crates: the Teams client and Skills scanner reuse the dependencies already in `pebrel_app`.
- Split the right-sidebar panel state so the Files/Git toggles and the Teams tab share one `toggle_tree` path instead of each tracking the details panel separately, keeping the tab highlight and drawer state in sync.

## 简体中文

### 新增

- 右侧栏新增原生 **Teams** 面板，直连本地 `orch-hub`：读取 `~/.pebrel-orch/hub.json`（仅回环地址，缺失时回退 `http://127.0.0.1:4318`），列出项目及其待审批项、成员与当前任务，可就地允许/拒绝审批，点击成员即聚焦对应终端窗格。轮询仅在 Teams 标签打开时运行，每次请求限时 2 秒，出错时保留上一次成功快照而不清空视图。
- 设置页新增内置 **Skills** 管理页：扫描 `~/.agents/skills`，并在存在对应 CLI 时同时纳入 `.claude/skills` 与 `.codex/skills`；解析每个 `SKILL.md` 的 frontmatter 名称与描述，可直接在编辑器中打开 `SKILL.md` 或其所在目录，并把技能同步到另一个 CLI 的根目录。同步会写入 sha2 指纹标记，覆盖非托管目录前先完整备份到 `<root>/.pebrel-backups`。

### 改进

- 本次发布零新增 crate：Teams 客户端与 Skills 扫描器复用 `pebrel_app` 既有依赖。
- 拆分右侧栏面板状态：Files/Git 切换与 Teams 标签统一走同一个 `toggle_tree` 路径，不再各自维护 details 面板，标签高亮与抽屉状态保持同步。

## Contributors

- [suzikuo](https://github.com/suzikuo)
