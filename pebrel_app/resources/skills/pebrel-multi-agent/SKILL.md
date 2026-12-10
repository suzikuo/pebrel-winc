---
name: pebrel-multi-agent
description: Orchestrate Pebrel teams, member panes and worktrees, tasks, approvals and delivery.
---

# Pebrel 多智能体编排

用 `pebrel env` 确认项目和 pane。先读取 `team_inbox`，按 Brief 在分配目录工作。收件会标记已读，义务状态独立保留。

从 `pending_obligations` 和 `next_allowed_actions` 选择工具，每次携带当前 `obligation_id` 和 `turn_epoch`。用 `submit_turn_artifact` 交付报告，`approve_review` 验收，`request_rework` 退回。`team_ask` 异步提问，`reply_ask` 把回复投递回原 Thread。

沿用任务池分派和报告路径。建队前确认阵容及权限，团队在线时先复用现有工位。设置角色路由、管理团队或操作 Thread 前，阅读[配置与运行手册](references/configuration.md)。
