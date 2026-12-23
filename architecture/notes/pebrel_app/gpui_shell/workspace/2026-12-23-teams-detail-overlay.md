# Teams 详情抽屉与成员实时流

## Status

已实现，随 Batch A 验收。

## Context

宽窗详情以前占用聊天列宽，窄窗详情覆盖聊天。全队名单、群参与者和头像卡的成员入口也会到达不同页面，有的入口直接替换聊天正文。

## Evidence

[工作区布局](../../../../../pebrel_app/src/gpui_shell/workspace/teams_panel/header.rs)分别拥有聊天区域和详情的覆盖位置。[成员详情](../../../../../pebrel_app/src/gpui_shell/workspace/teams_panel/chat_details.rs)与[实时流](../../../../../pebrel_app/src/gpui_shell/workspace/teams_panel/agent_stream.rs)共用导航返回和焦点链。

## Decision

各宽度把详情覆盖在聊天区域右侧。关闭时卸载详情，重开从当前群与全队名单首页进入。聊天记录、滚动和输入仍归原聊天实体。普通弹窗、详情和列表浮层采用主题的实色 `popover`，遮罩独立绘制。

成员页决定是否启动实时流。ACP 和无窗格 Pi RPC 请求成员事件流，有窗格的旧 Pi RPC 请求会话快照，PTY 通过终端定位操作打开。草稿按团队、成员与窗格恢复。成员页的输入实体标识该次流请求，回退或切换时释放该页任务。打开窄窗团队列表时暂停流请求。

## Rejected alternatives

宽窗并排改变聊天和输入宽度，影响已经挂载的聊天记录测量。为每个成员行预取流会使打开名单产生与人数相关的网络请求。

## Consequences

群成员管理、团队名单和消息头像进入同一成员详情与 Agent 编辑器。键盘返回在详情作用域内派发，输入法组合和组件补全先处理自身的 Esc。临时流草稿保存在面板实体内。

## Validation

[工作区测试](../../../../../pebrel_app/src/gpui_shell/workspace/teams_panel_tests/chat_workspace.rs)覆盖宽度、名单入口和请求计数。[成员流测试](../../../../../pebrel_app/src/gpui_shell/workspace/teams_panel_tests/rpc_stream.rs)通过临时端口检查流控制和 Esc 草稿恢复。

## Supersedes

替换 [详情和 Agent 编辑器](2026-12-22-teams-detail-and-member-editor.md)中的并排布局和独立详情页设计。

## Revisit when

实时流协议统一旧 Pi RPC 与无窗格会话，或聊天区域的宽度归属发生变化时。
