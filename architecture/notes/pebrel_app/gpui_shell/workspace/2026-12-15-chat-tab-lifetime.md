# 群聊的展示位置与轮询生命周期

## Status

Superseded by [Teams 主区的会话所有权](2026-12-22-teams-workspace-lifetime.md).

## Context

侧栏和工作区标签需要共享选群、消息、收件人和草稿。终端焦点变化会影响团队解析，原有侧栏在隐藏时停止轮询。

## Evidence

`workspace/details_panel.rs` 保存每个工作区的 Teams 实体。`teams_panel/mod.rs` 的 `set_active` 会根据工作目录重置项目解析，并在停用时取消任务。`teams_panel/actions.rs` 的输入框持有窗口内的焦点和草稿。

## Decision

工作区的 `WorkspaceTab::Chat` 只标记展示位置。激活时将原有 Teams 实体移到主区，保留最近的终端上下文，侧栏不重复挂载输入框。切回终端后按侧栏可见性恢复上下文和轮询。列表、对话和选择操作均由 `teams_panel/chat.rs` 提供。

## Rejected alternatives

每个位置独立创建面板会重复请求，也需要同步异步结果。两个位置同时渲染同一个输入框会产生两份布局、焦点命中区域和滚动尺寸。

## Consequences

每个工作区最多一个群聊标签。主区群聊显示期间，Teams 侧栏不重复占用宽度。该标签无终端进程，不写入终端会话快照。

## Validation

`details_panel_tests.rs` 覆盖重复打开、实体身份和草稿。`teams_panel_tests/chat.rs` 覆盖侧栏进退、协议选择和拍板失败。

## Supersedes

None

## Revisit when

产品需要同时展示多个不同群，或同一工作区需要独立绑定多个项目。
