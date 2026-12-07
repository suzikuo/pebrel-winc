# Pebrel Winc 2.6.1

## English

### Added

- Added `--group <id|name>` support to `pebrel tab new`, `pebrel ctl new-tab`, and the `tab.new` Runtime API command. Passing an existing tab group ID or name assigns the newly created tab directly to that group (and expands it); passing a new group name creates the profile tab group automatically before assigning the tab.

### Fixed

- Added default Qoder CLI installation directories (`~/.qoder/entry` and `~/.qoder/bin/qodercli`) to the Windows executable discovery fallback so already-running Pebrel instances can locate `qodercli` even before restarting to inherit updated user PATH entries.

## 简体中文

### 新增

- 为 `pebrel tab new`、`pebrel ctl new-tab` 及 Runtime API `tab.new` 新增 `--group <id|name>` 分组参数：传入已有分组 ID 或分组名时直接将新标签页归入并展开该分组；传入新分组名时自动创建并持久化分组后再归入，方便多 Agent 团队标签页自动归组管理。

### 修复

- 为 Windows 可执行文件兜底搜索路径补齐 Qoder CLI 默认安装目录（`~/.qoder/entry` 与 `~/.qoder/bin/qodercli`），避免安装器仅更新用户 PATH 时已运行的 Pebrel 进程找不到 `qodercli`。

## Contributors

- [suzikuo](https://github.com/suzikuo)
