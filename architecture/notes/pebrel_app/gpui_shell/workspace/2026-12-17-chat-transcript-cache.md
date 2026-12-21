# 群聊转录的缓存边界

## Status

Proposed

## Context

高刷新率 Windows 机器上，原生群聊标签在输入时会持续重绘整个工作区：输入框的 `InputState` 每次绘制都通知宿主，消息 Markdown 随之逐帧重建。需要让普通输入、非等价轮询和工作区通知不再重建转录，同时保留主题/缩放/新消息更新、滚动位置与焦点、IME、草稿。

## Evidence

- 上游 gpui-component `crates/ui/src/input/element.rs` 的 paint 尾部每帧无条件 `state.update(...cx.notify())`，因此 `TeamsPanel` 的祖先视图每帧都会被标脏。
- 所固定的 gpui 中 `ViewElement::prepaint` 的缓存命中要求 bounds、content mask、text style 相同，且 `!window.dirty_views.contains(entity_id)` 与 `!window.refreshing`。
- `.cached(...)` 在渲染该视图期间把 `window.refreshing` 置为 true，其内部嵌套的 cached 视图必然 miss；未调用 `.cached` 的实体走普通 `view.render`，不置该标志。
- 缓存视图的布局来自样式而非内容测量，auto 高度为 0；滚动的转录不能直接缓存为内容高度的自动尺寸。
- `ScrollHandle::scroll_to_bottom` 的标志只在被 `track_scroll` 的 div prepaint 时消费；缓存命中帧不 prepaint，会留下陈旧布防。

## Decision

- `TeamsPanel` 自身不调用 `.cached`：上游每帧通知会让它永远 miss，且其 `refreshing` 还会阻断嵌套缓存。
- 转录拆为兄弟视图 `teams_panel/chat_feed.rs` 的 `ChatFeed` 实体。它持有消息模型与 `ScrollHandle`，并拥有滚动容器；对 `TeamsPanel` 以 `flex_1().min_h_0().w_full()` 的确定视口尺寸 `.cached(...)`。这样输入重绘、工作区通知命中缓存时，消息卡片与 Markdown 零重建。
- 模型等价时 `sync_chat_feed` 不更新也不通知 feed；主题、布局或新消息改变模型时才重建。
- `TeamsPanel` 用 `chat_feed_dirty` 跨阶段记录“本帧 feed 确实会重绘”，仅在那一帧布防 `scroll_to_bottom`，避免缓存命中帧留下未消费标志把视图拉到底部。
- 缓存命中帧不会重建 debug selector；需要断言命中区域的测试在测量前显式重绘。

## Rejected alternatives

- 面板级 `.cached`：被上游绘制期 notify 阻断，且会阻断内部缓存。
- 只缓存消息列（内容高度）：缓存布局不测量内容，auto 高度为 0，滚动内容不可用。
- 绘制期 `cx.defer` 合并通知：推迟仍会逐帧重建 Markdown，只改变通知时机。
- 修改上游输入元素去掉每帧 notify：属于 fork 行为变更，影响所有输入控件，超出本任务边界。
- 继续用 `on_next_frame` 推进动画并靠时间阈值决定是否 notify：不 notify 的帧不会重建视图，链会断。

## Consequences

- 缓存命中帧不重新布局转录，滚动位置由 `ScrollHandle` 保持；新消息仅在模型变化帧布防贴底。
- 主题切换、仓库缩放/窗口尺寸变化、成员或消息内容变化会使缓存失效并完整重建。
- 修复输入卡顿后，工作区通知不再逐帧重建消息 Markdown；CPU 与整窗刷新次数随输入频率线性下降。

## Validation

- `pebrel_app/src/gpui_shell/workspace/details_panel_tests.rs` 覆盖：输入与工作区通知时 feed 不重绘、主题/缩放重绘、焦点、草稿、Enter 发送；滚动在通知与等效历史增长时保持、新消息不强制贴底、贴底时跟随。
- `pebrel_app/src/gpui_shell/workspace/teams_panel_tests/chat.rs` 覆盖群聊线程切换与过滤；其 debug bounds 断言前显式重绘。
- `cargo test ... -- teams_panel cached_chat_tab`：137 passed。

## Supersedes

None

## Revisit when

上游 gpui-component 允许输入控件在无变化时跳过绘制期通知，或 gpui 提供可测量内容的缓存视图；届时可再评估面板级缓存。
