# 临时团队借用现有终端窗格

## Status

待审阅。

## Context

标签、分屏标题和侧栏手柄已有独立的拖放手势。临时团队只需要现有窗格的身份，群聊可在主区和侧栏之间移动。

## Evidence

`workspace/windowing/terminal_transfer.rs` 在按下时记录标签的聚焦窗格或手柄对应窗格。`workspace/details_panel.rs` 提供当前窗口的存活窗格，`teams_panel` 已拥有 Hub 启动事件、轮询和群聊状态。

## Decision

由面板记录实际绘制的落点。工作区在松手时消费命中手势，保留 Alt 和跨窗行为优先级，在工作区更新结束后交由面板复核窗格身份。离线时面板暂存选择，等待已有轮询确认在线，超时、启动失败或隐藏面板时撤销等待。Hub 负责临时总线和绑定，解散只请求专用 DELETE。

## Rejected alternatives

按鼠标释放时的标签下标重新取窗格会受排序和焦点变化影响。固定延时后直接提交会在启动较慢时丢掉用户的选择。普通团队停机流程包含原窗格的生命周期操作。

## Consequences

单个终端标签只提交拖动开始时聚焦的窗格。一次选择多个窗格可使用多选浮层。写请求提交后切换项目或关闭视图会忽略过期返回，服务端已完成的操作可通过刷新团队列表查看。

## Validation

`teams/tests.rs` 覆盖旧响应和专用请求。`teams_panel_tests/ephemeral.rs` 覆盖离线启动、多选、真实拖放、保持分屏布局、错误反馈和解散返回。实际平台命中与服务联调需集中验证。

## Supersedes

None

## Revisit when

工作区统一拖放分发，或 Hub 更改窗格身份、绑定和解散契约时。
