# 团队工位的审批通道选择

## Status

待审阅

## Context

支持 ACP 的成员省略 transport 时会走终端截屏。未知提示又会在分派器内被直接上报，导致审批器无法应用当前模式。

## Evidence

`pebrel_app/resources/skills/pebrel-multi-agent/v2/test-auto-all.mjs` 对照了工位解析、会话选择和四种模式下的未知提示。`test-acp-adapter.mjs` 通过模拟适配器验证结构化权限请求。

## Decision

挂载团队的启动、恢复与切换共享 `scripts/cli-catalog.mjs` 的能力判断。支持 ACP 时默认选择适配器，显式 PTY 优先，Pi RPC 仍需选择。审批器负责模式与红线，终端分派器负责一次按键及验证。

## Rejected alternatives

为每个 CLI 增加截屏规则仍需等待屏幕刷新。并行启动终端和适配器会产生两份独立会话，审批和投递可能进入不同会话。

## Consequences

依赖外部适配器的工位需要相应命令。终端验证失败后转人工处理。零延时仅指省去可选等待，端到端仍有进程通信和渲染耗时。

## Validation

在隔离环境运行 `node --test test-auto-all.mjs test-acp-adapter.mjs test-orch-config.mjs`，覆盖默认通道、显式覆盖、红线、未验证按键与模式恢复。

## Supersedes

None

## Revisit when

运行时提供统一的通道协商、启动和会话所有权协议时重新评估选择逻辑。
