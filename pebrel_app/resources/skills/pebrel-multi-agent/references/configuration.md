# Pebrel 编排配置

在技能目录运行 `node v2/orch.mjs config show --bus <项目>/.agent-bus` 查询当前值。加 `--cli <name>` 可以缩小返回的 CLI 能力范围。用 `config validate` 检查字段，配置无效时退出码为 1。项目 daemon 在线时 CLI 查询当前进程，`--offline` 按本地文件和当前环境解析。MCP 的 `config_show` 和 `config_validate` 使用同一查询逻辑。

## 配置文件

| 文件 | 内容 |
| --- | --- |
| `references/cli-catalog.json` | CLI 别名、模型、启动参数、权限映射、TUI 就绪与退出、MCP 注入、原生审批 Hook 和成员提问限制 |
| `references/policy.json` | 审批、预授权列表、审批层阈值、会话重置、保活及临时工默认策略 |
| `<项目>/.agent-bus/policy.json` | 项目对默认策略的覆盖。字段见 `references/policy.schema.json` |
| `<项目>/.agent-bus/team.json` | 项目成员、回退 CLI、工作区配置及现有 `approval_mode`、`approval_policy` 覆盖 |
| `team-templates.json` | 可用 `team.mjs templates` 查询的角色和成员预设 |

策略按 **内置默认值 → 项目 `policy.json` → `team.json` → 环境变量 → daemon 启动参数 → 审批热更新** 生效。`team.json` 的 `approval_policy` 对应 `policy.json` 的 `approval`，兼容旧字段 `unattended`。会话重置、保活及审批层阈值在 daemon 启动时读取，存量工作席位的提问限制在下次启动其 CLI 时应用。在线查询显示已加载的运行值，校验读取当前磁盘文件。

保活支持 `ORCH_KEEPALIVE`、`ORCH_KEEPALIVE_INTERVAL_MS`、`ORCH_KEEPALIVE_MAX_COUNT`。重置空闲阈值支持 `ORCH_CACHE_TTL_MS`。审批模式和升级支持 `ORCH_APPROVAL_MODE`、`ORCH_UNATTENDED`、`ORCH_ESCALATION_TIMEOUT_SEC`。项目可以收窄内置只读命令列表。审批解析、作用域检查和系统红线继续由引擎执行。临时工预算限制声明的 `temp-` 席位，已有成员配置中的同 CLI 模型和回退档位可供临时工沿用。

```json
{
  "schema_version": 1,
  "approval_mode": "auto-safe",
  "approval": { "extra_redline_patterns": ["example-protected-target"] },
  "session_reset": { "cross_run": true, "cache_ttl_ms": 300000 },
  "keepalive": { "enabled": true, "interval_ms": 240000, "max_count": 3 },
  "temporary_workers": { "max_concurrent": 2 }
}
```

## CLI 能力

新增 CLI 条目时声明 `aliases`、`flags`、`permissions`、`tui` 及其适用能力。`tui.clear` 和 `tui.exit` 使用单个斜杠命令，缺少命令时填写 `null`。`worker_guardrails` 支持禁用工具参数和提示，也支持厂商的启动代理配置。现有示例覆盖 QoderCLI、Pi、Claude 和 Antigravity。成员用 `team_ask` 向当前工作流负责人提问，回复进入原 Thread。Pi 从当前席位的启动扩展连接 stdio MCP 桥，该桥在 daemon 重启后重新读取连接信息。需要手工投递时用 `orch send`。

```json
{
  "aliases": ["example"],
  "flags": { "model": "--model", "prompt_interactive": "-i" },
  "tui": { "clear": "/new", "exit": "/quit", "ready_pattern": "^ready>$" },
  "mcp": { "config_flag": "--mcp-config" },
  "worker_guardrails": { "deny_flag": "--exclude-tools", "deny_format": "comma", "prompt_flag": "--append-system-prompt" }
}
```

运行 `node scripts/cli-catalog.mjs validate` 校验能力目录，用 `show --cli <name>` 查看单个条目。成员的团队身份由 `team.json` 的 `id` 决定，`lead` 保留面向用户的提问工具。


## Thread 协议与角色路由

用 `orch thread-create --file thread.json` 创建协议线程。`id` 指定线程 ID，`protocol` 接受 `pipeline`、`review-pair`、`brainstorm`、`pair-chat` 或声明式 JSON 对象。`participants` 将成员 ID 映射为协议角色。`moderator` 指定主持人。`pipeline` 还需要现有的 `run_id`。

```json
{
  "id": "release-review",
  "protocol": "review-pair",
  "participants": { "writer": "impl", "reviewer": "review" }
}
```

用 `orch thread-show --id release-review` 读取当前状态与 `revision`。`orch thread-override --id release-review --file override.json` 接受当前 `revision` 和可选的 `state`、`participants`、`moderator`。要强制完结，使用协议声明的终态。

项目 `team.json` 可以设置 `collaboration_routes.review`、`collaboration_routes.curation` 与 `collaboration_routes.escalation`。每个字段接受成员 ID 或 `role:<团队角色>`。未配置时，根据团队的评审角色和协调者路由。协议可另行声明 `escalation_target`。

`team_inbox` 在读取时标记消息 `seen`，并给出当前 `pending_obligations` 和 `next_allowed_actions`。提交义务时携带其中的 `obligation_id` 和 `turn_epoch`。`team_ask` 立即返回，`reply_ask` 会将回复投递到提问者的收件箱。

`sticky` 复用同一 Thread 的会话，`snapshot` 在新会话恢复最多 30 行工作摘要，`clean` 使用新会话且省略摘要。现有 `session_reset` 字段仍可读取，以兼容既有项目配置，调度器使用 Thread 的上下文模式决定何时切换。共享窗格必须确认新会话身份后才会接收另一个 Thread 的内容。


## 团队运行手册

### 角色

- **`lead`** 对接用户，确认目标、阵容和权限，负责跨团队调度与最终汇报。团队在线时，把详细分析和实现交给 `pm` 与成员，保持用户可随时打断。紧急接手须在任务记录中注明原因。
- **`pm`** 负责架构和产品决策、拆分任务、写 Brief、验收与返工。先复用空闲成员，在已批准的 `temporary_workers` 预算和模型档位内增减临时成员。按需调 QA，验收后关闭临时工位。
- **`dev` / `qa`** 签收任务，按 Brief 在分配的工作目录执行，提交约定路径的报告。研发负责编译和单测，QA 负责约定的黑盒验收。用 `team_ask` 向当前协议负责人提问，答复进入原 Thread 的收件箱。
- **`approver`** 按项目审批模式处理权限请求。审批和审计由 daemon 负责，用户处理升级到人工的请求。

### 核心入口

以下命令在技能目录运行。`orch` 指 `node v2/orch.mjs`。在其他目录调用时使用脚本绝对路径，或传入相应的 `--bus <项目>/.agent-bus`。

| 目的 | 入口（常用最小参数签名，常规操作无需先查 `--help`） |
| --- | --- |
| 看身份、进度与任务 | `orch whoami` · `orch status` · `orch job-list [--run <id>] [--state <s>]` |
| 查配置和 CLI 能力 | `orch config show [--cli <name>]` · `orch config validate` · `team.mjs models --cli <c>` |
| 建队与调整阵容 | `team.mjs show\|templates --root <dir>` · `team.mjs init --root <dir> --template <full-dev\|lean\|review-pair>` · `team.mjs add --root <dir> --id <id> --role <r> --cli <c> --model <m> [--mode auto]` |
| 启动工位与绑定 | `team.mjs spawn --root <dir> --role <id> --cwd <dir> [--window <w>] [--prompt "..."]` · `orch member-add --id <id> --role <r> --pane <n>` |
| 建 Run / 入池 / 发消息 | `orch run-create --id <run> --title <t> --root <dir>` · `orch job-add --run <run> --id <job> --title <t> --role <r> [--brief <path>]` · `orch send --from <id> --to <id> --body <text>` |
| 启动任务池、看板与 Hub | `node v2/orch-daemon.mjs --launch tab --root <dir> --bus <dir>/.agent-bus` · `node v2/board.mjs --launch split --bus <dir>/.agent-bus` · `orch hub start` |
| MCP 收件与交付 | `team_inbox` · `submit_turn_artifact` · `approve_review` · `request_rework` · `reply_ask` |
| MCP 协作与配置 | `team_send` · `team_ask` · `config_show` · `config_validate` |

冷门子命令可查 `orch help`。CLI 能力从 `cli-catalog.json` 查询，项目策略从 `policy.json` 与 `team.json` 查询，角色预设由 `team-templates.json` 提供。

### 硬红线

1. 建队前确认角色、人数、CLI、模型、权限及临时工预算，获得用户同意后再创建 pane 或 worktree。复用现有在线工位。
2. **先落盘，后派发，再汇报。** 把 `run_id`、任务、依赖与 Brief 写入任务池，确认入库后再通知成员。用任务池状态作为汇报依据。
3. 团队在线时通过任务池派发研发和验收，禁止用 CLI 内置后台子代理绕过团队。无可用成员的紧急接手须记录理由。
4. 仅编辑尚未开工的 `queued` 任务。执行中和已完成任务通过生命周期工具流转。追加需求新建任务并引用原任务。
5. 在分配目录内工作。涉及危险命令、受保护分支、凭据或越界写入时，按配置审计并升级审批。保留任务池 daemon 以便同步交付。
6. `team_inbox` 自动标记已读并返回 `pending_obligations` 和 `next_allowed_actions`。按返回值提交报告路径和摘要，每次携带当前 `obligation_id` 与 `turn_epoch`。验收后向协调者汇报 `run_id`、任务 ID 和终态。
