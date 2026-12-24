//! In-place collaboration popover above the chat composer capsule.

use super::*;

impl TeamsPanel {
    pub(super) fn collaboration_capsule(
        &mut self,
        composer_width: gpui::Pixels,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let open = self.chat_folds.collaboration_open;
        let focus = self.chat_folds.collaboration_focus(cx);
        let trigger_bounds = self.chat_folds.collaboration_trigger_bounds();
        let collaborators: Vec<(Member, bool)> = self
            .collaborating_members()
            .into_iter()
            .map(|(member, queued)| (member.clone(), queued))
            .collect();
        if collaborators.is_empty() {
            self.chat_folds.collaboration_open = false;
            return None;
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme().clone();
        let font = theme.font_size;
        let names: Vec<_> = collaborators
            .iter()
            .map(|(member, _)| participant_label(language, &self.data.members, &member.id))
            .collect();
        let count = format!("{} 个协作进行中", collaborators.len());
        let label = format!("{count} · {}", names.join("、"));
        let status = names
            .iter()
            .zip(&collaborators)
            .map(|(name, (_, queued))| {
                let state = if *queued { "新消息已排队" } else { "正在处理" };
                format!("{name} · {state}")
            })
            .collect::<Vec<_>>()
            .join("\n");
        let visible_count = collaborators.len().min(3);
        let stack_width = 24.0 + (visible_count.saturating_sub(1) as f32) * 18.0;
        let avatars = div()
            .relative()
            .flex_shrink_0()
            .w(px(stack_width))
            .h(px(24.0))
            .debug_selector(|| "teams-collab-avatars".into())
            .children(collaborators.iter().take(3).enumerate().map(|(index, (member, _))| {
                member_identity::avatar(&member.id, 24.0)
                    .absolute()
                    .left(px(index as f32 * 18.0))
                    .top_0()
                    .text_size((font * (12. / 14.)).min(px(14.)))
                    .border_1()
                    .border_color(theme.popover)
            }));
        let label_el = div()
            .flex_1()
            .min_w_0()
            .truncate()
            .debug_selector(|| "teams-collab-label".into())
            .text_size(font * (13. / 14.))
            .line_height(font * (20. / 14.))
            .font_weight(gpui::FontWeight::MEDIUM)
            .child(label.clone());
        let chevron_selector = if open { "teams-collab-chevron-up" } else { "teams-collab-chevron-down" };
        let chevron = div()
            .flex_shrink_0()
            .debug_selector(move || chevron_selector.into())
            .child(Icon::new(if open { IconName::ChevronUp } else { IconName::ChevronDown }).xsmall());
        let click_focus = focus.clone();
        let capsule = Button::new("teams-chat-collaboration")
            .small()
            .h_auto()
            .py_1()
            .px_2()
            .min_w_0()
            .max_w(gpui::relative(1.))
            .w_full()
            .justify_start()
            .rounded(theme.radius_lg)
            .custom(
                gpui_component::button::ButtonCustomVariant::new(cx)
                    .color(theme.group_box)
                    .foreground(theme.group_box_foreground)
                    .hover(theme.list_hover)
                    .active(theme.list_active),
            )
            .tooltip(status)
            .aria_label(label.clone())
            .debug_selector(|| "teams-chat-processing".into())
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(avatars)
                    .child(label_el),
            )
            .child(chevron)
            .on_click(cx.listener(move |panel, _, window, cx| {
                let next = !panel.chat_folds.collaboration_open;
                panel.chat_folds.collaboration_open = next;
                if next {
                    click_focus.focus(window, cx);
                } else if let Some(input) = &panel.chat_input {
                    input.update(cx, |state, cx| state.focus(window, cx));
                }
                cx.notify();
            }));
        let bounds_sink = trigger_bounds.clone();
        let trigger = div()
            .relative()
            .flex_shrink_0()
            .child(capsule)
            .child(
                gpui::canvas(move |bounds, _, _| bounds_sink.set(bounds), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            );
        if !open {
            return Some(trigger.into_any_element());
        }
        let mut rows = v_flex().w_full().min_w_0().gap_1();
        for (member, queued) in &collaborators {
            let member_id = member.id.clone();
            let name = format::member_name(member);
            let state_label = if *queued { "新消息已排队" } else { "正在处理" };
            let dot = if *queued { theme.warning } else { theme.success };
            let job = self
                .job_title(member)
                .or(member.current_job_id.as_deref())
                .unwrap_or("暂无任务")
                .to_owned();
            let row_selector = format!("teams-collab-member-{member_id}");
            let avatar_selector = format!("teams-collab-avatar-{member_id}");
            let status_selector = format!("teams-collab-status-{member_id}");
            let aria = format!("{name} · {state_label} · {job}");
            let member_for_click = member_id.clone();
            rows = rows.child(
                Button::new(SharedString::from(row_selector.clone()))
                    .ghost()
                    .w_full()
                    .h_auto()
                    .px_2()
                    .py_1()
                    .justify_start()
                    .rounded(theme.radius)
                    .debug_selector({
                        let selector = row_selector.clone();
                        move || selector.clone()
                    })
                    .aria_label(aria)
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        panel.chat_folds.collaboration_open = false;
                        panel.show_chat_detail(chat_details::ChatDetailView::Members, cx);
                        panel.open_chat_member(member_for_click.clone(), window, cx);
                        cx.notify();
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .debug_selector({
                                        let selector = avatar_selector.clone();
                                        move || selector.clone()
                                    })
                                    .child(member_identity::avatar(&member_id, 24.0)),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(font * (13. / 14.))
                                            .line_height(font * (18. / 14.))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .child(name),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(font * (11. / 14.))
                                            .line_height(font * (16. / 14.))
                                            .text_color(theme.muted_foreground)
                                            .child(job),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_1()
                                    .debug_selector({
                                        let selector = status_selector.clone();
                                        move || selector.clone()
                                    })
                                    .child(div().size(px(6.0)).rounded_full().bg(dot))
                                    .child(
                                        div()
                                            .text_size(font * (11. / 14.))
                                            .line_height(font * (16. / 14.))
                                            .text_color(theme.muted_foreground)
                                            .child(state_label),
                                    ),
                            ),
                    ),
            );
        }
        let popover_width = (composer_width - px(16.0)).clamp(px(240.0), px(320.0));
        let out_bounds = trigger_bounds.clone();
        let popover = v_flex()
            .id("teams-collab-popover")
            .debug_selector(|| "teams-collab-popover".into())
            .track_focus(&focus)
            .tab_index(0)
            .key_context("TeamsCollabPopover")
            .absolute()
            .bottom(px(40.0))
            .left_0()
            .w(popover_width)
            .occlude()
            .p_2()
            .gap_1()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .shadow_lg()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(move |panel, event: &gpui::MouseDownEvent, window, cx| {
                if out_bounds.get().contains(&event.position) {
                    return;
                }
                if panel.chat_folds.collaboration_open {
                    panel.chat_folds.collaboration_open = false;
                    if let Some(input) = &panel.chat_input {
                        input.update(cx, |state, cx| state.focus(window, cx));
                    }
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(|panel, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    panel.chat_folds.collaboration_open = false;
                    if let Some(input) = &panel.chat_input {
                        input.update(cx, |state, cx| state.focus(window, cx));
                    }
                    cx.notify();
                }
            }))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .px_1()
                    .pb_1()
                    .child(
                        div()
                            .text_size(font * (12. / 14.))
                            .line_height(font * (16. / 14.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("协作成员"),
                    )
                    .child(
                        div()
                            .text_size(font * (11. / 14.))
                            .line_height(font * (16. / 14.))
                            .text_color(theme.muted_foreground)
                            .child(format!("{} 人", collaborators.len())),
                    ),
            )
            .child(rows);
        Some(trigger.child(popover).into_any_element())
    }
}
