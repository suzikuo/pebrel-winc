//! Terminal tab layout and split-divider gestures.
use super::*;

impl NebulaWorkspace {
    /// Terminal tab 的内容区：单叶直渲、缩放态聚焦 pane 满卡，否则按
    /// 分屏树递归铺陈。
    pub(super) fn render_terminal_tab(
        &self,
        tab_ix: usize,
        active_focus: bool,
        cx: &mut Context<'_, Self>,
    ) -> gpui::AnyElement {
        let Some(WorkspaceTab::Terminal { tree, panes, focused, zoomed, broadcast }) =
            self.tabs.get(tab_ix)
        else {
            return div().into_any_element();
        };
        if *zoomed || tree.is_leaf() {
            let Some(pane) = self.tabs[tab_ix].primary_terminal_pane() else {
                return div().into_any_element();
            };
            let ordinal = pane_header::pane_order(tree)
                .iter()
                .position(|id| *id == pane.id)
                .map_or(1, |at| at + 1);
            return self.render_terminal_pane(
                tab_ix,
                pane,
                ordinal,
                pane_header::header_visible(panes.len()),
                active_focus,
                *zoomed,
                *broadcast,
                pane_header::HeaderCorners { top_left: true, top_right: true },
                cx,
            );
        }
        let mut path = Vec::new();
        let order = pane_header::pane_order(tree);
        self.render_split_node(
            tab_ix,
            tree,
            &mut path,
            panes,
            active_focus.then_some(*focused),
            &order,
            *broadcast,
            pane_header::HeaderCorners { top_left: true, top_right: true },
            cx,
        )
    }

    /// 递归渲染分屏树。Split 节点 = flex 容器：first 占 `relative(ratio)`、
    /// 分隔条固定 `DIVIDER_GAP`、second 吃剩余（与 `pebrel_split::layout`
    /// 的切割数学等价到 ±divider×ratio ≤ 2px；比例在提交时按真实视口吸附
    /// 整格，不累积漂移）。节点视口与 pane 矩形经 canvas prepaint 回写
    /// 帧记录，供拖拽换算与方向导航消费。
    /// `order` 是本 tab 的 pane 视觉次序（序号徽章的来源）：每层递归都传同一
    /// 份，不在叶子里重新遍历子树——那样每个叶子都会把自己算成 1。
    ///
    /// `corners` 标记这个子树是否还贴着卡片的上两角。GPUI 的 `overflow_hidden`
    /// 只按**矩形**裁剪，不跟圆角，所以带不透明底色的标题条会直接盖住卡片
    /// 圆角（用户 08-23 报的「上面一行越界」）。谁该收角只能由树位置决定，
    /// 在这里逐层往下传。
    #[allow(clippy::too_many_arguments)]
    fn render_split_node(
        &self,
        tab_ix: usize,
        node: &SplitTree<u64>,
        path: &mut Vec<bool>,
        panes: &[TerminalPane],
        focused: Option<u64>,
        order: &[u64],
        broadcast: bool,
        corners: pane_header::HeaderCorners,
        cx: &mut Context<'_, Self>,
    ) -> gpui::AnyElement {
        match node {
            SplitTree::Leaf(id) => {
                let Some(pane) = panes.iter().find(|pane| pane.id == *id) else {
                    return div().into_any_element();
                };
                let ordinal = order.iter().position(|other| other == id).map_or(1, |at| at + 1);
                self.render_terminal_pane(
                    tab_ix,
                    pane,
                    ordinal,
                    true,
                    focused == Some(*id),
                    false,
                    broadcast,
                    corners,
                    cx,
                )
            },
            SplitTree::Split { direction, ratio, dragging, first, second, .. } => {
                let direction = *direction;
                // Interactive drag uses a lightweight overlay. Keeping the
                // committed ratio here avoids rebuilding/reflowing both terminal
                // grids for every high-frequency pointer event.
                let show_ratio = *ratio;
                let dragging = *dragging;
                let key = (tab_ix, path.clone());
                let store = self.split_bounds.clone();
                let probe = gpui::canvas(
                    move |bounds, _, _| {
                        store.borrow_mut().insert(key.clone(), bounds);
                    },
                    |_, _, _, _| (),
                )
                .absolute()
                .inset_0();

                path.push(false);
                let first_el = self.render_split_node(
                    tab_ix,
                    first,
                    path,
                    panes,
                    focused,
                    order,
                    broadcast,
                    corners.first_child(direction),
                    cx,
                );
                path.pop();
                path.push(true);
                let second_el = self.render_split_node(
                    tab_ix,
                    second,
                    path,
                    panes,
                    focused,
                    order,
                    broadcast,
                    corners.second_child(direction),
                    cx,
                );
                path.pop();

                let drag_path = path.clone();
                let drag_start_ratio = *ratio;
                let divider_id =
                    SharedString::from(format!("split-divider-{tab_ix}-{drag_path:?}"));
                let bar_color =
                    if dragging { cx.theme().primary } else { cx.theme().border.opacity(0.35) };
                // 视觉线 DIVIDER_GAP，命中区向两侧各扩 HIT_SLOP（旧壳同参）。
                let hit = div()
                    .id(divider_id)
                    .absolute()
                    .map(|hit| match direction {
                        SplitDirection::LeftRight => hit
                            .top_0()
                            .bottom_0()
                            .left(px(-HIT_SLOP))
                            .w(px(DIVIDER_GAP + HIT_SLOP * 2.0))
                            .cursor_col_resize(),
                        SplitDirection::TopBottom => hit
                            .left_0()
                            .right_0()
                            .top(px(-HIT_SLOP))
                            .h(px(DIVIDER_GAP + HIT_SLOP * 2.0))
                            .cursor_row_resize(),
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                            this.split_drag = Some(SplitDrag {
                                tab: tab_ix,
                                path: drag_path.clone(),
                                direction,
                                preview_ratio: drag_start_ratio,
                                close_target: None,
                                last_notified: std::time::Instant::now(),
                            });
                            if let Some(WorkspaceTab::Terminal { tree, .. }) =
                                this.tabs.get_mut(tab_ix)
                                && let Some(SplitTree::Split { preview_ratio, dragging, .. }) =
                                    tree.node_mut(&drag_path)
                            {
                                *preview_ratio = None;
                                *dragging = true;
                            }
                            cx.notify();
                        }),
                    );
                let divider = div()
                    .relative()
                    .flex_shrink_0()
                    .map(|bar| match direction {
                        SplitDirection::LeftRight => bar.w(px(DIVIDER_GAP)).h_full(),
                        SplitDirection::TopBottom => bar.h(px(DIVIDER_GAP)).w_full(),
                    })
                    .bg(bar_color)
                    .child(hit);

                div()
                    .size_full()
                    .relative()
                    .flex()
                    .map(|el| match direction {
                        SplitDirection::LeftRight => el.flex_row(),
                        SplitDirection::TopBottom => el.flex_col(),
                    })
                    .child(probe)
                    .child(
                        div()
                            .min_w_0()
                            .min_h_0()
                            .map(|el| match direction {
                                SplitDirection::LeftRight => el.h_full().w(relative(show_ratio)),
                                SplitDirection::TopBottom => el.w_full().h(relative(show_ratio)),
                            })
                            .child(first_el),
                    )
                    .child(divider)
                    .child(div().flex_1().min_w_0().min_h_0().child(second_el))
                    .into_any_element()
            },
        }
    }

    /// 分隔条拖拽的指针移动：指针位置 → 原始比例 → 轻量预览线（常规带跟手、
    /// 关闭区钉边示意"松手即关"）。pane flex、终端网格与 PTY 都不追预览，
    /// 松手后才做一次结构提交。高频鼠标事件最多按 120Hz 通知绘制。
    pub(super) fn update_split_drag(
        &mut self,
        event: &gpui::MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.split_drag.is_none() {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            let position = event.position;
            self.finish_split_drag(position, window, cx);
            return;
        }
        let raw = match self.split_drag_raw_ratio(event.position, window, cx) {
            Some(raw) => raw,
            None => return,
        };
        let preview_ratio = pebrel_split::preview_ratio(raw);
        let close_target = pebrel_split::drag_close_target(raw);
        let Some(drag) = self.split_drag.as_mut() else { return };
        let changed = (drag.preview_ratio - preview_ratio).abs() > f32::EPSILON
            || drag.close_target != close_target;
        if !changed {
            return;
        }
        let close_changed = drag.close_target != close_target;
        drag.preview_ratio = preview_ratio;
        drag.close_target = close_target;
        if close_changed || drag.last_notified.elapsed() >= Duration::from_millis(8) {
            drag.last_notified = std::time::Instant::now();
            cx.notify();
        }
    }

    /// Visual-only divider/close preview. It lives above the stable pane tree,
    /// so moving it does not invoke `TerminalElement::prepaint` with new bounds.
    pub(super) fn split_drag_visual(&self, cx: &mut Context<'_, Self>) -> Option<gpui::AnyElement> {
        let drag = self.split_drag.as_ref()?;
        let viewport = self.split_bounds.borrow().get(&(drag.tab, drag.path.clone())).copied()?;
        let visual = split_drag_visual_geometry(
            drag.direction,
            to_split_rect(&viewport),
            drag.preview_ratio,
            drag.close_target,
        );
        let line = visual.divider;
        let close = visual.close_area.map(|area| {
            div()
                .absolute()
                .left(px(area.x))
                .top(px(area.y))
                .w(px(area.w))
                .h(px(area.h))
                .bg(cx.theme().warning.opacity(0.12))
        });
        Some(
            div()
                .absolute()
                .inset_0()
                .children(close)
                .child(
                    div()
                        .absolute()
                        .left(px(line.x))
                        .top(px(line.y))
                        .w(px(line.w))
                        .h(px(line.h))
                        .bg(cx.theme().primary.opacity(0.88)),
                )
                .into_any_element(),
        )
    }

    /// 当前拖拽的指针位置 → 未钳制原始比例（依赖上一帧节点视口记录）。
    fn split_drag_raw_ratio(
        &self,
        position: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Option<f32> {
        let drag = self.split_drag.as_ref()?;
        let viewport = self.split_bounds.borrow().get(&(drag.tab, drag.path.clone())).copied()?;
        let (cell_w, line_h) = TerminalView::cell_metrics(window, cx);
        let cell = match drag.direction {
            SplitDirection::LeftRight => f32::from(cell_w),
            SplitDirection::TopBottom => f32::from(line_h),
        };
        Some(pebrel_split::drag_ratio(
            drag.direction,
            to_split_rect(&viewport),
            DIVIDER_GAP,
            cell,
            f32::from(position.x),
            f32::from(position.y),
        ))
    }

    /// 松手：关闭区按被挤压侧收尾（仅当那一侧是单叶——子树不做整树误杀，
    /// 按钳制带提交）；常规带比例吸附整数单元格后写回提交值。
    pub(super) fn finish_split_drag(
        &mut self,
        position: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let raw = self.split_drag_raw_ratio(position, window, cx);
        let Some(drag) = self.split_drag.take() else { return };
        let viewport = self.split_bounds.borrow().get(&(drag.tab, drag.path.clone())).copied();
        let (cell_w, line_h) = TerminalView::cell_metrics(window, cx);
        let cell = match drag.direction {
            SplitDirection::LeftRight => f32::from(cell_w),
            SplitDirection::TopBottom => f32::from(line_h),
        };

        // 先裁定拖拽关闭；借用两段式（close_pane 需要 &mut self）。
        let mut close_target: Option<u64> = None;
        if let (Some(raw), Some(WorkspaceTab::Terminal { tree, .. })) =
            (raw, self.tabs.get_mut(drag.tab))
        {
            if let Some(squeezed_second) = pebrel_split::drag_close_target(raw) {
                if let Some(SplitTree::Split { first, second, .. }) = tree.node_mut(&drag.path) {
                    let child = if squeezed_second { second.as_ref() } else { first.as_ref() };
                    if let SplitTree::Leaf(id) = child {
                        close_target = Some(*id);
                    }
                }
            }
        }
        if let Some(pane_id) = close_target {
            // 繁忙 pane 会先弹确认框而不会立刻 remove_leaf；必须先清掉拖拽态，
            // 否则确认框背后会残留一条永久高亮的分隔线。
            if let Some(WorkspaceTab::Terminal { tree, .. }) = self.tabs.get_mut(drag.tab)
                && let Some(SplitTree::Split { preview_ratio, dragging, .. }) =
                    tree.node_mut(&drag.path)
            {
                *preview_ratio = None;
                *dragging = false;
            }
            self.request_close_pane(drag.tab, pane_id, window, cx);
            cx.notify();
            return;
        }

        if let Some(WorkspaceTab::Terminal { tree, .. }) = self.tabs.get_mut(drag.tab) {
            if let Some(SplitTree::Split { ratio, preview_ratio, dragging, .. }) =
                tree.node_mut(&drag.path)
            {
                if let (Some(raw), Some(viewport)) = (raw, viewport) {
                    let vp = to_split_rect(&viewport);
                    let extent = match drag.direction {
                        SplitDirection::LeftRight => vp.w,
                        SplitDirection::TopBottom => vp.h,
                    };
                    *ratio = pebrel_split::commit_ratio(
                        pebrel_split::preview_ratio(raw),
                        extent,
                        DIVIDER_GAP,
                        cell,
                    );
                }
                *preview_ratio = None;
                *dragging = false;
            }
        }
        cx.notify();
    }
}
