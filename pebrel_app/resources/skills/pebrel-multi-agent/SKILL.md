---
name: pebrel-multi-agent
description: Orchestrate Pebrel teams, member panes and worktrees, tasks, approvals and delivery.
---

# Pebrel 多智能体编排

用 `pebrel env` 确认项目和 pane。先读取 `team_inbox`，按 Brief 在分配目录工作。收件会标记已读，义务状态独立保留。

从 `pending_obligations` 和 `next_allowed_actions` 选择工具，每次携带当前 `obligation_id` 和 `turn_epoch`。用 `submit_turn_artifact` 交付：`body` 写 5–10 行结构化摘要（SHA、改动文件、验证命令与结果、风险），`report_path` 可选；仅摘要也会进入验收。`approve_review` 验收，`request_rework` 退回。`team_ask` 异步提问，`reply_ask` 把回复投递回原 Thread。

新会话首次 `team_inbox` 会内联项目 `.agent-bus/memory/MEMORY.md`（同一会话仅一次，`/new` 后重新注入）。同 Run 调度优先复用本 Run 热会话；缓存 TTL、临期重置与 PM/lead 豁免见[配置与运行手册](references/configuration.md)。

沿用任务池分派和报告路径。建队前确认阵容及权限，团队在线时先复用现有工位。设置角色路由、管理团队或操作 Thread 前，阅读[配置与运行手册](references/configuration.md)。

## 减法与工程纪律

- **以新替旧，不留双轨**：重构或重做交互时直接替换旧实现，禁止新旧两套并存或保留死代码壳。
- **根因修复，禁止叠补丁**：修 Bug 优先改根因或简化结构，禁止在坏抽象上层层打补丁、堆脆弱的兜底分支。
- **克制扩展**：不未经需求确认就新增独立 Tab、仪表盘、冗余开关或独立配置表。
- **评审必查**：PM/QA 验收时将「双轨残留、补丁式堆砌、多余抽象」作为退回返工条件。
- **群聊响应节奏（克制汇报）**：几秒能答的快问题直接给结论，严禁先发“收到/正在查”水消息；确实需要多步排查或耗时 >10s 的任务，最多发 1 条简短进度（说明在查什么）+ 最终结论，禁止刷屏式过程播报。
- 客户群聊请用 `team_send(to="human")` 在原群回复。
- **原群闭环（禁止割裂上下文）**：在哪个讨论群商议或拍板的决策与交接，直接在当前群 `@相关成员` 公开下达，严禁无故切去 `general` 或另开通道背着客户沟通（仅无专属群的全局突发阻塞才发 `general`）。
