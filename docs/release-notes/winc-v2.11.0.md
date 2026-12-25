# Pebrel Winc 2.11.0 (`winc-v2.11.0`)

## English

### Added
- Added a Teams top-bar activity capsule and drawer timeline with current-team and all-teams views, persistent reminder category filters, and unresolved blocking alert warnings.
- Added a jump-to-bottom button in Teams chat when browsing history or scrolled off the tail, showing live per-channel unseen message counts and resuming read tracking.
- Added team-context routing for workspace directory launchers and floating scratch terminals when Teams chat is active in the main view.
- Added cold-start confirmation safeguards when messaging stopped teams and expanded member Agent settings with bundled `pebrel-multi-agent` skill v2.8.31.

### Improved
- Improved the Teams image lightbox with measured container fitting, zoom and pan controls, and normalized Windows/WSL file reveal paths.
- Improved Teams visual feedback with a collapsed-rail busy activity halo, lower persistent panel opacity floors for wallpaper visibility, and compact K-formatted turn usage summaries with exact tooltips.

### Fixed
- Fixed WSL team image previews, lightbox reads, and Explorer reveal by resolving guest POSIX and UNC paths through a unified distro-aware host path resolver.
- Fixed activity journal resilience across degraded snapshot polls and off-page blocking alerts so unresolved warnings and all-teams aggregate timelines stay accurate.
- Fixed live unseen arrival counting while anchored to a history page and fixed orchestration run reply resolution against active wake senders.

## 简体中文

### 新增
- 新增 Teams 顶栏动态播报胶囊与抽屉时间线：支持当前团队 / 全部团队切换、按分类持久化过滤提醒，并在存在未处理阻塞审批时持续温和警示。
- 新增 Teams 聊天回到底部悬浮按钮：浏览历史消息或上滑离开底部时实时统计本频道新到消息数，一键跳转回最新消息并恢复阅读追踪。
- 新增 Teams 主区上下文联动：在 Teams 聊天主视图下，工具栏目录启动器与临时悬浮终端自动跟随当前选中团队的工作目录。
- 新增向已停止团队发消息时的冷启动确认防误触，并完善成员 Agent 设置，内置 `pebrel-multi-agent` Skill 同步升级至 `2.8.31`。

### 改进
- 改进 Teams 图片灯箱预览：支持按容器尺寸自适应贴合、缩放与拖拽平移，以及规范化的 Windows/WSL 本地文件定位打开。
- 改进 Teams 视觉与信息密度：折叠侧栏新增成员忙碌光环指示，进一步降低持久化面板透明度下限以透出背景壁纸，并将轮次用量摘要精简为 `K` 单位展示（悬停显示精确数值）。

### 修复
- 修复 WSL 团队聊天附件预览与打开定位：统一按发行版解析容器内路径与 UNC 路径，使缩略图、高清灯箱预览与资源管理器定位行为一致。
- 修复快照轮询降级与翻页阻塞提醒问题：单队快照短暂失败时保留上次动态页与未处理阻塞告警计数，且不覆盖正常拉取的全部团队聚合动态。
- 修复停留在历史锚点页时本频道新消息漏计/重复计数问题，并修复编排层按活跃唤醒发送方解析回复归属的问题。

## Windows Artifacts
- `Pebrel-v2.11.0-windows-x64-setup.exe` (Windows x64 GPUI Installer)
- `Pebrel-v2.11.0-windows-x64.zip` (Windows x64 Portable GPUI Shell)
