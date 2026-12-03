# Pebrel Winc 2.6.0

## English

### Added

- Added managed cold-start support for Antigravity (`agy`) in Runtime API commands (`agent.start`, `agent.fork`, and `runtime.orchestrate`), and added bounded assistant reply extraction to Pi and Oh My Pi `done` hooks so `pebrel agent delegate` automatically returns worker output while skipping error and aborted turns.
- Added push-based mobile terminal screen streaming (`pane.screen.subscribe` and `pane.screen.ack`) with bounded live history windows, frame timing diagnostics, desktop tab group sync for mobile clients, and reverse-proxy pairing route support.
- Added upstream Pebrel `main` features through `bbba1e1c`, including the global window show/hide shortcut (`window_toggle_hotkey`), foreground CLI launch-option and Codex profile session restore, and isolated administrator workspace snapshots.

### Improved

- Improved Settings appearance consistency with upstream theme surfaces, crisp 1px inset glass card edges, and background media parity while keeping Pebrel Winc's optional Settings opacity-follow mode, Scratch Terminal shortcut customization, and Plugin Center.
- Improved terminal scrollback viewport stability during width reflow and side-panel ignore scanning performance from upstream.

### Fixed

- Fixed Windows tray localization and attention indicators, multi-session startup edge cases, and provider SVG line endings from upstream.

## 简体中文

### 新增

- 新增 Runtime API 对 Antigravity（`agy`）的托管冷启动支持（覆盖 `agent.start`、`agent.fork` 与 `runtime.orchestrate`），并为 Pi / Oh My Pi 的 `done` Hook 补齐有界回复正文提取，使 `pebrel agent delegate` 可自动回传执行结果（错误与中断回合不转发正文）。
- 新增面向移动端的终端画面推送流（`pane.screen.subscribe` / `pane.screen.ack`）、有界实时历史窗口、帧耗时诊断、桌面 Tab 分组同步以及反向代理配对路由支持。
- 合并官方 Pebrel `main` 分支至 `bbba1e1c` 的新增功能，包括全局窗口显隐快捷键（`window_toggle_hotkey`）、前台 CLI 启动参数与 Codex Profile 会话恢复，以及管理员工作区独立快照恢复。

### 改进

- 改进设置页与上游主题表面色、1px 内高光玻璃卡片和背景介质表现的一致性，同时完整保留 Pebrel Winc 的设置页透明度跟随开关、临时终端快捷键自定义与插件中心。
- 合并上游宽屏重排时的回滚视口位置保持与侧栏忽略规则扫描性能优化。

### 修复

- 合并上游 Windows 托盘本地化与提醒红点修复、多会话启动修复以及 Provider SVG 换行符归一化修复。

## Contributors

- [suzikuo](https://github.com/suzikuo)
