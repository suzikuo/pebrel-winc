# 历史积压拦截、审批员模型单一来源与人类清空水位

## Status

Proposed for review.

## Context

Teams IM 需要在停队重启后避免旧聊天积压误触成员，同时让审批员模型只有一个真实配置来源，并让清空全员群成为仅影响人类查看者的持久水位。三项能力都涉及消息生命周期，但作用域不同：待确认积压只阻止尚未开始的普通聊天投递；审批员模型只影响审批引擎与配置投影；清空水位只隐藏人类历史，不改原始消息。

## Evidence

旧实现中，冷启动或重新挂载后的调度器会直接投递所有 `queued` 聊天；审批员模型分别出现在环境变量、`approver.json`、成员行与 `team.json.llm_guard`，界面与运行解析不一致；而清空聊天若删除消息会破坏 Agent 上下文、任务与待投递队列。

## Decision

- **截点与逐接收人 hold**：`delivery_cutpoint` 在明确停队（`POST /members/stop-team`）时记录当前最大消息 `rowid` 并标记为待本次启动消费；该 `stop_team` 截点只服务下一次启动门，之后独立异常冷启重新采样当前尾部作为 `cold_start` 兜底。普通重连不重置既有 `held`/已恢复项与批次版本。启动门在首个 reconcile 前运行一次，若门控事务失败则明确令启动失败而不是继续放行调度。只把截点内从未尝试投递的普通 `chat/reply/steer` 按接收人持久化为 `held`。直达写 `messages.status='held'`，广播只把该接收人的回执改为 `held`。已有的投递尝试（`delivery_wakes`）、已进入 turn（`turn_wake_messages`）与已投递回执全部排除。持有记录存于 `delivery_holds` / `delivery_hold_state`，批次版本只在新增 hold 时递增；重跑或重连不会重置已恢复项。`delivery_work` 视图、调度提交前复核、运行中注入判断与 `recordWakeAttempt` 共同过滤 `held`。恢复/跳过在一个事务内按批次版本或明确项 ID 条件更新，前者回到队列，后者只跳过该接收人回执并保留历史，同时写审计与事件。
- **审批员模型**：`approver.mjs` 的 `resolveApproverModel` 是唯一投影来源：`ORCH_APPROVER_MODEL` 只读覆盖，其次 `v2/approver.json` 的 `model`，最后沿用旧部署默认值。旧成员模型与 `llm_guard` 不再参与解析。在线保存写入 `approver.json` 后热重载审批引擎并返回 `approver_model_apply`；离线保存由 Hub 写同一文件并标明 `next_start`。
- **主控待生效 Agent**：`member-agent-pending.mjs` 在 `team.json` 的成员上保存 `pending_agent`，实时 `members` 行与实时 roster 字段保持不变。`PUT /team` 对主控的 Agent 改动也只暂存为 `pending_agent`，不再借 `syncTeamMembers` 覆盖运行投影。`resolveTeamRole` 在下一次真实启动时使用待生效配置；Hub 复用已有真实窗格时只发送真实运行配置并标记 `launch_kind=reuse`，且复用决策优先于待生效 CLI 的通道类型；只有确实以新配置新建或绑定新会话的路径（`fresh`/`bindSpawnedSeat`/新 headless 会话）才把待生效配置迁移为 live，重绑同一会话保持待生效。daemon 的新 headless 绑定先按即将启动的有效配置和 roster 通道规则校验 adapter 资格，再启动会话；runtime host 的 `start` 明确区分复用同 slot 现有会话（`created:false`）与真正创建新会话（`created:true`），缺失 `created` 不视为新建。只有 host 明确确认 `created:true` 后才发布 `members` 投影并把启动配置写入 roster 实时字段；`pending_agent` 按有效启动配置完整匹配（含显式 `mode:null`/`effort:null` 表示清空，仅旧记录缺键时兼容为未约束），匹配则应用清除，启动期间写入的更新暂存值则保留到下一次真实启动。复用、重复或并发绑定保留实际运行配置与待生效值；启动失败时实时投影与 `pending_agent` 都保持不变。手动 spawn 与常驻恢复共用的 `bindSpawnedSeat` headless 路径遵循同一规则。
- **清空水位**：`thread_visibility_watermarks` 按 `(thread_id, viewer='human')` 持久化单调推进的 `cleared_rowid`。清空接口必须携带确认时锁定的同群 `tail_rowid`，同时单调推进人类已读游标；所有人类分页、全局消息页、回复、线程摘要、未读与快照路径统一加水位过滤，其他查看者与 Agent 视图、原始消息及投递队列不受影响。

## Rejected alternatives

在消息表删除清空范围内的行会破坏 Agent 上下文、审计与待投递任务；用单一全局清空水位无法在多群间保持独立；把 `held` 仅保存在内存无法跨重启防误触；把审批员模型同步回成员行或 `llm_guard` 会保留双轨并继续让旧值覆盖真实配置。

## Consequences

明确停队后的旧聊天在用户确认前不会唤醒成员，新消息仍在截点之外按原规则投递。`GET /messages/pending` 只读，不调用会 ACK 任务的 `packageInbox`。审批配置响应同时返回五个字段的审批员模型投影与本次写入是否已热生效。清空只隐藏人类可见历史，不改变消息状态、义务或任务池。

## Validation

`test-teams-polish-b.mjs` 覆盖截点/兜底门、逐接收人 hold、直达/广播/运行中注入、恢复与跳过幂等/过期批次、GET 无副作用、快照与事件、审批员模型热更与环境只读、主控在线/离线暂存与真启动迁移（含隔离 mounted Hub+daemon+mock runtime host 的真实新启动 Qoder 配置、复用宿主会话与并发绑定不改 live/pending、显式 mode/effort 清空请求跨启动保留并在下一次真实启动生效、启动期间新暂存值保留、host 缺失 created 不误判新建、bindSpawnedSeat 失败与成功、复用窗格优先、启动失败保留 pending 与实时投影）、清空水位与确认期间新消息；同时回归 `test-delivery.mjs`、`test-chat-undo.mjs`、`test-chat-joint.mjs`、`test-thread-unread.mjs`、`test-member-management.mjs`、`test-member-quota.mjs`、`test-orch-config.mjs`、`test-orch-isolation.mjs`、`test-command-inbox.mjs`。

## Supersedes

None.

## Revisit when

需要跨项目统一清空水位、策略化选择可 hold 的消息类别，或审批员模型支持多 endpoint 配置时，再扩展对应表与投影。
