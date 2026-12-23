# Teams 标签的团队展开与频道列表

## Status

Proposed

## Context

Teams 标签在同一个面板实体内绘制宽窗侧栏和窄窗浮层。选中团队的频道与会话原先绑定在同一份快照上，浏览其他团队的频道必须先切换会话。

## Evidence

[`orch-hub.mjs`](../../../../../pebrel_app/resources/skills/pebrel-multi-agent/v2/orch-hub.mjs) 代理的 `GET /threads` 依赖 daemon。完整项目快照支持本地只读成员和历史投影。轻量请求可以在完整快照失败时成功，因而只能证明频道列表可读。

## Decision

面板按项目 ID 保存展开选择。团队名负责会话导航，行箭头只改变展开状态。首次绑定默认展开，后续轮询保留用户的折叠状态。

已选团队继续使用现有快照。展开的其他团队通过轻量接口加载频道，每个项目合并进行中的请求。折叠暂停后续刷新，项目退出注册表时丢弃缓存和请求，团队切到前台时由快照接管摘要。

跨团队选中频道时将项目和频道写入同一次查询。新建讨论需要目标团队的完整在线快照和可邀请成员。快照失败时保留该团队的重试入口。

## Rejected alternatives

- 按展开行获取完整快照会重复加载成员、任务和消息。
- 用频道列表的成功状态打开新建表单，可能在完整快照失败时显示空成员列表。

## Consequences

后台团队停止时可继续显示缓存摘要，切过去后沿用既有离线历史。冻结的本地成员投影可以用于查看历史，创建讨论需要 daemon 提供的成员数据。

## Validation

[`chat_workspace.rs` 的 GPUI 用例](../../../../../pebrel_app/src/gpui_shell/workspace/teams_panel_tests/chat_workspace.rs) 验证独立展开、键盘激活、跨队频道和新建、快照失败后重试。[缓存用例](../../../../../pebrel_app/src/gpui_shell/workspace/teams_panel/discussion_sidebar.rs) 验证折叠、切队和移除时的迟到数据。

## Supersedes

None

## Revisit when

Hub 提供离线轻量频道投影，或提供独立的可写成员投影时，重新评估后台加载与新建讨论的前置条件。
