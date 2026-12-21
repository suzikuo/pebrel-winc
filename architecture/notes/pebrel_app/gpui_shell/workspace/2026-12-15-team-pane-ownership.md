# 团队侧栏按成员归属跟随

## Status
整合候选。

## Context
成员可在与团队根目录无关的仓库工作，切换到成员窗格会让仅按 cwd 解析的侧栏丢失团队。

## Evidence
`teams_panel/fetch.rs` 每轮已有项目列表，Hub 的 `buildSummary` 已读取成员快照。先前摘要只包含计数。

## Decision
摘要附带 `member_bindings`，仅投影 pane_id 和 worktree。原生面板保留手选项目，自动匹配依次采用窗格、最长工作树、标签组和原根目录规则。旧 Hub 缺少该字段时可复用当前项目快照中的窗格归属。

## Rejected alternatives
逐项目取快照会增加轮询请求。仅反推 worktree 命名无法覆盖异仓库路径。

## Consequences
摘要大小随成员数增加。绑定更新受已有摘要缓存时效影响。新字段为空数组代表已无绑定。

## Validation
`teams_panel_tests/wsl.rs` 覆盖跨仓库窗格、路径分量边界、组和根目录回退及旧版兼容。

## Supersedes
None

## Revisit when
Hub 直接提供包含活动窗格归属的统一项目解析时。
