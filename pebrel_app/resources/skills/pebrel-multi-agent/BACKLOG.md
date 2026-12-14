# Pebrel Multi-Agent 后续演进任务池（Backlog）

> 对应 V2 任务池 Run ID: `backlog-roadmap`（`role: backlog`，待用户拍板排期后激活）

## 1. `cache-keepalive-v2` — 有限窗口智能缓存保活
- **背景**：Prompt Cache（通常 5 分钟 TTL）缓存读约 0.1× 成本，未命中重算约 1.0×；任务进行中的短等待（6~15 分钟）保活可省 60%~80%，但长空闲（>40 分钟）保活会反亏。
- **护栏设计**：
  1. **仅限 Run 进行中触发**：Run 状态为 `running` 且仍有其他活跃 Job 在执行时生效；Run 结束后立即停保（交由既有 Cache-Aware Reset 的 `/clear` & `/compact` 处理）。
  2. **硬上限**：每 4 分钟（可配置）保活 1 次，单次等待最多保活 **3 次**（约 12~15 分钟），超限自动停保。
  3. **有意义心跳 & 无抖动**：优先保护上下文最重的 `pm`（角色可配置），发送极简进度同步而非无意义 `ping`，同时 `orch-daemon` 标记 `keepalive_in_flight` 忽略该轮状态切换抖动。

## 2. `pebrel-skill-manager` — Pebrel 内置 Skill 管理模块
- **状态**：🟡 部分落地（2026-12-07，Run `20261207-pebrel-v27`，job `pebrel-skill-manager` 已关）：设置页 Skills 模块（扫描官方/Claude/Codex 根、官方优先排序、按 CLI 同步含冲突备份与指纹、SKILL.md/目录打开、hub 控制台入口）已交付并 QA PASS；「随 `pebrel.exe` 打包官方 Skill、升级自动对齐」剩余范围已另立 `pebrel-skill-packaging`。
- **背景**：`pebrel-runtime` 与 `pebrel-multi-agent` 高度依赖 Pebrel CLI 版本（如 `--group` 等新参数），手动同步易版本漂移。
- **方向**：在 `Pebrel-winc` 设置页增加内置 Skills 管理模块，随 `pebrel.exe` 打包官方 Skill，升级时自动对齐 `~/.agents/skills/`（支持本地修改冲突保护），并提供一键启停/打开 `orch-hub` 控制台入口。

## 3. `ceo-delegation-guard` — 强化 CEO（`lead`）严禁越权直接写业务代码护栏
- **复盘**：当团队成员已在线且就绪时，CEO 容易出于“改动不大/想快点”而自己直接编辑业务代码，破坏了“CEO 统筹、PM 拆解、研发实现、QA 验收”的多 Agent 分工闭环。
- **改进**：在 `SKILL.md` 中将“有团队在线时 CEO 严禁直接修改业务源码（一律通过任务书派发 PM/团队）”升级为硬性红线，并在 Wave 1 文档同步中一并落地。

## 4. `pm-temp-worker-policy` — 产研主管弹性招聘/裁撤临时工规范
- **状态**：✅ done（2026-12-07，落地 `SKILL.md` §0「主管弹性用工规范」：多独立并行子任务或专项排障触发、同档位模型、并发 1–2 上限、任务结束即 `member-remove` + 关 Pane）。
- **目标**：当任务池出现多个可并行且无文件/编译锁冲突的独立子任务，或专项问题需要支援时，授权 `pm` 评估并申请/拉起临时工（默认同档位模型、同时最多 1–2 名），完成即裁撤（`member-remove` + 关闭 Pane），避免常驻资源浪费。
- **落点**：写入 `SKILL.md` 的产研主管（`pm`）职责与动态扩缩容章节。

## 5. `job-edit-merge-support` — 支持 `queued` 任务编辑 / 补充说明 / 删除合并
- **状态**：✅ done（2026-12-07，Run `20261207-job-edit`：db/daemon/stdio MCP/CLI Web 全链路落地，非 queued 一律 409 `job_not_editable`；Hub 零改动透传；test-v2 5/5、test-hub 15/15）。
- **目标**：对尚未开工的 `queued` 状态任务支持修改标题、角色、优先级、依赖及补充说明，或删除重复项（已 `running`/`done` 保持只读保护）。
- **范围**：`v2/db.mjs`、`v2/orch-daemon.mjs`（`PATCH /jobs/:id`、`DELETE /jobs/:id`）、`v2/orch.mjs`（`job-edit`、`job-delete`）、`v2/web/` 任务池 `queued` 卡片内联编辑/删除按钮 + 单测。
  - **QA 按需临时工 & 去重**：小改动不设 QA；大功能/安全/联调任务待研发交卷后再由 `pm` 临时拉起 QA，验收完即裁撤；研发只做编译+核心单测，黑盒 E2E/安全/视口截图统一交 QA，消除重复劳动。

## 6. `task-panel-grouping-ui` — 优化 Web 任务池展示（分区 + 历史折叠 + 待办状态关联）
- **状态**：✅ done（2026-12-07，Run `20261207-orch-hardening`：`renderJobs` 三区「执行中/待办池/已完成历史」、`assigned`「待签收」徽章、历史 `<details>` 默认折叠、backlog「已转入 <run>」启发式；QA harness 26 断言全过）。
- **目标**：解决待办草稿与活跃 Run 混排、已拆解开工待办仍显 `QUEUED`、已完成历史 Run 过长的问题。
- **范围**：Web 任务池拆分为「执行中 / 待办池 (Backlog) / 已完成历史（默认折叠）」三区；活跃 Run 置顶；已转入正式 Run 的待办清晰标注关联 Run，不再误导为未开工。

## 7. `orch-two-phase-dispatch` — 单门拉取（Single-Door Pull）+ 两阶段签收租约
- **状态**：✅ done（2026-12-07，Run `20261207-orch-hardening`：`queued→assigned→running` + 30s 租约、每成员每轮 1 条门铃、`team_inbox` 自动签收、`job_ack`；test-v2 11/11、test-hub 15/15、QA PASS）。
- **目标**：从协议层根治双消息注入撞车与“DB 显示 `running` 但 Pane 实际空闲”的假运行问题。
- **设计**：
  1. 单飞门铃：每个成员空闲且有待办时仅发 1 条门铃提示，Agent 调 `team_inbox` 一次性拉取打包好的待签收 Job + 未读消息；
  2. 两阶段签收：调度器仅标 `assigned`（30s 租约），Agent 调 MCP 签收后才转 `running`，超时未签收自动回退 `queued` 重派。

## 8. `orch-eliminate-blind-waits` — 消除 `orch-daemon` 四处盲猜与固定等待
- **状态**：✅ done（2026-12-07，Run `20261207-orch-hardening`：`pebrelWaitFn` wait-seq 替代 750ms/600ms、`qodercli|claude` 免扫屏、审批 `verified`；test-v2 #8–#11 覆盖）。
- **目标**：彻底消灭任务卡死与幽灵审批，减少人工干预。
- **范围**：
  1. `/clear` 与 `/compact` 后用 `pebrel pane wait --after-seq` 替代 `750ms` 硬等；
  2. ConPTY 审批员用 `pane wait --after-seq` 替代固定 `sleep` + 500ms 盲轮询；
  3. 支持原生 `/hook/pre-tool-use` 的 CLI（`qodercli`/`claude`）关闭屏幕正则扫屏，杜绝幽灵审批；
  4. 审批按键发送后校验 `state_change_seq` 推进或弹窗消失再置终态。

## 9. `multi-repo-workspace-roots` — 支持单团队绑定多仓库目录（Multi-Repo Workspace）
- **目标**：解决 1 个团队同时维护多个独立目录/仓库（如任务系统、业务系统、客户端）时，切换 Panel 无法自动识别归属同一团队的问题。
- **设计**：
  1. `team.json` 与 `registry.json` 支持 `roots[]` 多目录数组（团队仍共用唯一一份 `.agent-bus/`）；
  2. Pebrel 右侧栏与 `orch-hub` 采用两级匹配：优先按 `cwd` 命中 `roots[]` 任意前缀，兜底按当前 Tab 所属 Pebrel `group` 名匹配；
  3. 成员与 Job 支持指定目标子仓库 `repo`。
  - **Windows + WSL 双环境兼容**：`roots[]` 与路径匹配强制同时支持 Windows 路径与 WSL 路径（`/home/...`、`~`、`\\wsl.localhost\<distro>\...`），在面板内提供可视化多仓工作区管理与「单仓 / 宏观工作区」胶囊切换。

## 10. `pebrel-sidebar-ui-overhaul` — Pebrel 原生 `Teams` 右侧栏 UI 与交互深度重构
- **目标**：解决当前右侧栏“只有几个静态按钮、无法查看任务/成员/报告详情、UI 信息堆砌”的问题。
- **范围**：
  1. 对标 Pebrel 原生 Git/文件面板视觉语言，改为紧凑分段标签（`概览 / 任务 / 消息 / 报告`）减少纵向堆砌；
  2. 点击任务卡片可展开查看完整说明、依赖、负责人、summary，并一键用 Pebrel 内置文档 Tab 打开 `brief.md` / `report.md`；
  3. 点击成员卡片支持展开详情（`persona`、CLI/模型/权限、当前任务）与一键 `focus_pane`；
  4. 新增「报告」页直接列出本 Run 与历史报告，点击在 Pebrel 内原生渲染阅读；
  5. 支持面板内快捷配置团队与多仓工作区。

## 11. `member-single-restart` — 离线成员单点一键重启（含审批员）
- **目标**：当单个成员或审批员掉线（`offline`）时，无需停掉重建整个团队，支持在右侧栏和 Web 面板的离线成员卡片上点「↻ 重启」单独拉起并重新绑定 `pane_id`。
- **范围**：`v2/orch-hub.mjs` 新增 `POST /api/projects/:id/members/:memberId/restart`（普通成员走 `v2/team.mjs spawn`，审批员重拉 ConPTY Tab 并回写 `orch-daemon`）；Pebrel 右侧栏与 Web 面板为 `offline` 成员卡片展示一键重启按钮。
