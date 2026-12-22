# Teams 主区的会话所有权

## Status

Implemented.

## Context

右侧 Teams 和主区聊天共用一个面板。切回终端时，侧栏可见性和终端路径会改变该面板的轮询与团队选择。窗口工具条同时需要显示跨团队待办，关闭聊天标签后也要能恢复会话。

## Evidence

`workspace/workspace_teams.rs` 创建每个窗口的 Teams 实体。`workspace/render.rs` 从 `WorkspaceTab::Chat` 挂载它。`teams_panel/fetch.rs` 的 registry 查询和跨队待办列表可同时给工具条与当前团队视图提供数据。终端菜单可以复用同一查询的主动解析入口。

## Decision

打开时由唯一的 Chat 标签持有会话实体。标签关闭后由窗口保管该实体，以便继续更新工具条并恢复会话。Teams 保留显式团队选择，每队记录上次频道，每个团队和频道组合持有草稿、转录滚动和详情导航。普通轮询以团队和频道为输入。终端菜单发起带窗格实体和路径的主动解析，提交结果前核对该来源仍有效。终端上下文也可作为创建团队或绑定协调席位的默认值。

## Rejected alternatives

由侧栏持有实体会让终端焦点与 Files/Git 的布局参与会话生命周期。为工具条各队重复查询审批会增加请求，并可能让提示与项目列表使用不同快照。只缓存当前频道会在换队后丢失阅读位置和详情导航。

## Consequences

Files/Git 使用当前标签的有效可见性，终端保存的抽屉开关、选项和宽度继续用于终端。工具条主体恢复会话，待办按钮进入最新待办对应团队的审批区。Team 和频道身份变化会替换在途快照请求，切离频道时暂停其报告读取，恢复该频道时续取。聊天状态随窗口生命周期存留。

## Validation

`details_panel_tests.rs` 覆盖唯一入口、侧栏恢复、草稿和跨队审批路由。`teams_panel/workspace_chat.rs` 的测试核对相同频道 ID 在不同团队的草稿、滚动和详情隔离。终端解析继续使用 `teams_panel/route.rs` 的路径规则。

## Supersedes

[群聊的展示位置与轮询生命周期](2026-12-15-chat-tab-lifetime.md)

## Revisit when

同一窗口支持多个并排 Teams 会话，或会话需要跨进程恢复。
