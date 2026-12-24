# Pebrel Winc 2.10.0 (`winc-v2.10.0`)

## English

### Added
- Added a standalone Teams collaboration workspace tab with a collapsible left team/channel rail, main chat canvas, and a unified on-demand right detail drawer covering group info, full team roster, tasks, approvals, watchers, and reports.
- Added in-place member Agent editing accessible in two clicks from any conversation (via the detail drawer roster or chat avatar menu), supporting live hot-switching, offline next-start staging, and per-member context soft limits.
- Added image paste/drop hosting with bounded inline thumbnails, full-size image lightbox preview, clickable local path links, and cross-process attachment garbage collection.
- Added manual context compaction (`compact` / `compact-with-instructions`) and per-CLI compact commands, plus opt-in coordinator stale-session auto-reset in the bundled `pebrel-multi-agent` skill (v2.8.28).
- Added in-place collaboration settings popover, top-bar approval alert strip, and cross-team command center navigation.

### Improved
- Improved Teams chat readability with long-message folding, local timestamps, short model badges, selectable `@mention` text, and unified persistent surface transparency while keeping interactive popovers and dialogs opaque.
- Improved keyboard navigation across Teams dialogs and pickers, including IME-safe Escape layering that closes one overlay at a time without intercepting terminal Escape.
- Improved WSL multi-agent host stability using generation-fenced host metadata and fail-closed disband cleanup.

### Fixed
- Fixed project auto-follow priority so exact `cwd` and pane bindings take precedence over tab group fallbacks.
- Fixed pane-less RPC/ACP candidate verification during live Agent switches and prevented test runs from polluting the global `registry.json`.
- Fixed member dialog picker keyboard selection, label visibility, and stale quota signal handling after single-member RPC stops.

## 简体中文

### 新增
- 新增独立 **Teams 协作主区标签页**：采用类 IM 三栏布局（可折叠左侧团队/频道栏、中间聊天主区、右侧按需详情抽屉），一站式承接群信息、全队成员、任务、审批、脚本监控与运行报告，摆脱终端右侧栏割裂与切窗格跳动。
- 新增 **成员 Agent 快捷编辑**：从任意会话经顶栏「详情」或聊天头像菜单两击直达，支持在线热切换、离线/主控下次启动生效配置，以及按成员设置上下文软上限。
- 新增 **图片粘贴/拖拽托管与富媒体预览**：支持聊天消息与草稿内联缩略图、点击放大灯箱预览、本地路径直达打开以及跨进程附件安全回收。
- 新增 **手动上下文压缩与主控超时自动重置**：内置 `pebrel-multi-agent` Skill 同步升级至 `2.8.28`，支持按 CLI 压缩上下文及可选的 `lead` 闲置会话自动重置。
- 新增 **原位协作设置浮层**、聊天顶栏按需审批提醒横条与跨团队总控导航。

### 改进
- 改进 Teams 聊天阅读体验：支持长消息折叠、本地时间戳、短模型徽标、`@提及` 文本可选中复制，以及持久化面板透明度跟随（弹窗/菜单/卡片保持实色高对比）。
- 改进 Teams 弹窗与选择器键盘交互：支持输入法安全的分层 `Esc` 关闭（逐层关闭且不拦截终端 `Esc`）。
- 改进 WSL 多 Agent 宿主稳定性：采用带代次隔离的宿主元数据文件与严格解散清理。

### 修复
- 修复团队自动跟随优先级：`cwd` 精确路径与窗格绑定优先于标签分组兜底。
- 修复无窗格 RPC/ACP 成员热切换时的候选校验问题，并彻底隔离自动化测试避免污染全局 `registry.json`。
- 修复成员编辑弹窗选择器键盘选中、标签显示及单成员 RPC 停止后的滞后配额信号误触发问题。

## Windows Artifacts
- `Pebrel-v2.10.0-windows-x64-setup.exe` (Windows x64 GPUI Installer)
- `Pebrel-v2.10.0-windows-x64.zip` (Windows x64 Portable GPUI Shell)
