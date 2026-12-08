# Pebrel Winc 2.9.0 (`winc-v2.9.0`)

## Highlights / 核心亮点

- **Teams 右侧栏全面升级与四态成员管理**
  - 概览展示全量任务池进度（完成 / 进行 / 排队 / 失败）并自动过滤已归档 Run；
  - 成员管理升级为四态生命周期：**上班（拉起/重启）**、**下班（临时撤下）**、**放假（`on_leave`，启动团队不默认拉起）**、**开除（永久移出团队）**；
  - 右侧栏 `⋯` 菜单新增一键**「打开任务看板」**（新 Tab 运行 TUI `board.mjs`）与**「解散团队」**；
  - Runtime CLI 新增 **`pebrel pane close --force`**，彻底解决 `qoder` / `agy` 撤不下的问题。
- **WSL 原生独立团队支持**
  - 官方 Skill 双端自动同步至 WSL，`WSLENV` 透传 `PEBREL_PANE_ID` / `PEBREL_CLI`，Windows `orch-hub` 聚合 WSL 侧守护进程。
- **V2 多 Agent 编排大升级（已内置同步最新版 `pebrel-multi-agent` Skill）**
  - **P16 审批引擎**：零 HTTP 模型纯本地 0ms `auto-safe` 模式 + 本会话同类放行 + `attention` 即时触发 + 夜间防卡死自动驳回；
  - **P22 同仓防撞**：自动 Worktree 隔离 + Rust 共享 `CARGO_TARGET_DIR` + `merge_queue` 串行合入；
  - **P26 异常自愈与脚本模块**：daemon 原生识别 `output token limit` / `429` 自动续跑与欠费熔断 + `.agent-bus/scripts/` 伴生脚本托管；
  - **自学习记忆 & GC**：`MEMORY.md` 骨架 + SQLite `memories` + `orch gc`；
  - **Web 控制台 P0 + P1 重构**：Obsidian Dark 风格、记忆 Tab、`Cmd/Ctrl+K` 命令面板、原生 SVG DAG 拓扑、**已完成任务一键归档**、**待签收唤醒一键清空**。
- **Windows 稳定性与无黑框修复**
  - 消除 `pebrel` CLI 子命令与 `orch-daemon` 的黑窗口闪烁，修复 UTF-8 BOM 与重启静默问题。

## Windows Artifact
- `Pebrel-v2.9.0-windows-x64.zip` (Portable x64 GPUI Shell)
