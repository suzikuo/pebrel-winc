//! Transcript view cached independently of the chat composer.
//!
//! The composer's `InputState` repaints and notifies every frame while it is
//! laid out, which dirties every ancestor view (including `TeamsPanel`). Keeping
//! the transcript in a sibling entity lets its `.cached(...)` prepaint survive
//! those composer repaints.

use super::*;
use crate::i18n::UiLanguage;
use crate::teams::{JointReview, Member};
use gpui_component::button::ButtonCustomVariant;
use std::collections::HashMap;

#[derive(Default, PartialEq)]
pub(super) struct ChatFeedModel {
    pub(super) project_id: Option<String>,
    pub(super) members: Vec<Member>,
    /// Visible messages in render order (oldest first).
    pub(super) messages: Vec<TeamMessage>,
    /// Pre-quoted reply previews keyed by target message id.
    pub(super) replies: HashMap<String, String>,
    /// Per-card local drafts/errors/submit overrides mirrored from the panel.
    pub(super) card_entries: HashMap<String, cards::CardEntry>,
    /// Native text inputs for card feedback keyed by (message id, question id).
    pub(super) card_inputs: HashMap<(String, String), Entity<InputState>>,
    /// Joint-review records keyed by source message id through `message_id`.
    pub(super) joint_reviews: Vec<JointReview>,
}

impl ChatFeedModel {
    pub(super) fn latest(&self) -> Option<String> {
        self.messages.last().map(|message| message.id.clone())
    }

    /// Rendered tail identity: message id plus the server rowid that confirms
    /// exactly how far this frame has shown.
    pub(super) fn tail(&self) -> Option<(String, u64)> {
        self.messages.last().map(|message| (message.id.clone(), message.seq))
    }
}

pub(super) struct ChatFeed {
    panel: gpui::WeakEntity<TeamsPanel>,
    scroll: gpui::ScrollHandle,
    model: ChatFeedModel,
    #[cfg(all(test, feature = "gpui-test-support"))]
    pub(super) render_count: usize,
}

impl ChatFeed {
    pub(super) fn new(panel: gpui::WeakEntity<TeamsPanel>, scroll: gpui::ScrollHandle) -> Self {
        Self {
            panel,
            scroll,
            model: ChatFeedModel::default(),
            #[cfg(all(test, feature = "gpui-test-support"))]
            render_count: 0,
        }
    }

    pub(super) fn model(&self) -> &ChatFeedModel {
        &self.model
    }

    pub(super) fn set_model(&mut self, model: ChatFeedModel) {
        self.model = model;
    }
}

impl Render for ChatFeed {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "gpui-test-support"))]
        {
            self.render_count += 1;
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        let mut feed = v_flex().w_full().gap_3().pr_3().pb_2();
        if self.model.messages.is_empty() {
            feed = feed.child(
                div()
                    .py_3()
                    .px_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .debug_selector(|| "teams-messages-empty".to_owned())
                    .child(language.text(Message::WorkspaceTeamsChatEmptyStream)),
            );
        } else {
            for message in &self.model.messages {
                feed = feed.child(chat_message_card(
                    message,
                    &self.model,
                    &self.panel,
                    language,
                    window,
                    cx,
                ));
            }
        }
        div()
            .relative()
            .size_full()
            .min_h_0()
            .child(
                div()
                    .id("teams-chat-stream")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .debug_selector(|| "teams-chat-stream".to_owned())
                    .child(feed),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .right_0()
                    .bottom_0()
                    .w(px(12.0))
                    .child(gpui_component::scroll::Scrollbar::vertical(&self.scroll)),
            )
    }
}

fn chat_message_card(
    message: &TeamMessage,
    model: &ChatFeedModel,
    panel: &gpui::WeakEntity<TeamsPanel>,
    language: UiLanguage,
    window: &mut Window,
    cx: &mut Context<ChatFeed>,
) -> gpui::AnyElement {
    let theme = cx.theme().clone();
    let from = participant_label(language, &model.members, &message.from_id);
    let body = sanitize_message_body(&message.body, language);
    let mentions = chat_mentions::scan_mentions(&message.body, &model.members);
    let targets = match message.to_id.trim() {
        "" | "human" | "user" => Vec::new(),
        "all" => chat_mentions::group_target_ids(message, &mentions),
        id => vec![id],
    };
    let kind_lower = message.kind.trim().to_ascii_lowercase();
    let show_kind = !matches!(kind_lower.as_str(), "" | "chat" | "reply");
    let kind_label = message_kind_label(language, &message.kind);
    let kind_color = if kind_lower == "decision" || kind_lower == "override" {
        theme.primary
    } else {
        super::views::message_kind_color(&theme, &message.kind)
    };
    let time = message.created_at.as_deref().map(short_time).unwrap_or_default().to_owned();
    let own = matches!(message.from_id.as_str(), "human" | "user");
    let member = model.members.iter().find(|m| m.id == message.from_id);
    let avatar_badge = member_identity::avatar(&message.from_id, 26.0);
    let fg = theme.foreground;
    let bubble = if own { theme.primary.opacity(0.12) } else { theme.secondary };
    // Only tiny plain replies can use the header's intrinsic width. Never
    // give Markdown a preferred width larger than its padded content box.
    let card_message = message.card.is_some();
    let compact = !card_message && body.chars().take(5).count() <= 4 && body.chars().all(char::is_alphanumeric);
    let mut card = v_flex()
        .id(SharedString::from(format!("teams-message-row-{}", message.id)))
        .gap_1()
        .px_3()
        .py_2()
        .rounded_lg()
        .max_w(if card_message { gpui::relative(0.9) } else { gpui::relative(0.78) })
        .when(!compact, |card| card.flex_1())
        .min_w_0()
        .bg(bubble)
        .on_mouse_down(
            MouseButton::Right,
            chat_listener(panel, {
                let message = message.clone();
                move |panel, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    panel.message_menu(message.clone(), event.position, window, cx);
                }
            }),
        )
        .when_some(message.reply_to.as_deref(), |card, id| {
            let line = model.replies.get(id).cloned().unwrap_or_else(|| format!("↩ 回复 {id}"));
            card.child(div().text_xs().truncate().text_color(theme.muted_foreground).child(line))
        })
        .border_1()
        .border_color(if own { theme.primary.opacity(0.28) } else { theme.border.opacity(0.45) })
        .debug_selector({
            let id = message.id.clone();
            move || format!("teams-message-{}", id)
        })
        .child(
            h_flex()
                .items_center()
                .flex_wrap()
                .gap_1()
                .min_w_0()
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(from),
                )
                .children(targets.into_iter().enumerate().map(|(index, target)| {
                    let selector = if index == 0 {
                        format!("teams-message-target-{}", message.id)
                    } else {
                        format!("teams-message-target-{}-{index}", message.id)
                    };
                    let member = model.members.iter().find(|member| member.id == target);
                    let label = format!("@{}", participant_label(language, &model.members, target));
                    if member.is_none() {
                        return div()
                            .text_xs()
                            .px_1()
                            .rounded_full()
                            .bg(theme.primary.opacity(0.14))
                            .text_color(theme.primary)
                            .debug_selector(move || selector.clone())
                            .child(label)
                            .into_any_element();
                    }
                    let member_id = target.to_owned();
                    let project_id = model.project_id.clone();
                    Button::new(SharedString::from(selector.clone()))
                        .xsmall()
                        .rounded(px(12.))
                        .custom(
                            ButtonCustomVariant::new(cx)
                                .color(theme.primary.opacity(0.14))
                                .foreground(theme.primary)
                                .hover(theme.primary.opacity(0.23))
                                .active(theme.primary.opacity(0.32)),
                        )
                        .debug_selector(move || selector.clone())
                        .label(label)
                        .on_click(chat_listener(panel, move |panel, _, window, cx| {
                            panel.open_chat_message_member(project_id.as_deref(), &member_id, window, cx);
                        }))
                        .into_any_element()
                }))
                .when(show_kind, |row| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .px_1()
                            .rounded_full()
                            .bg(kind_color.opacity(0.15))
                            .text_color(if own { fg } else { kind_color })
                            .debug_selector({
                                let id = message.id.clone();
                                move || format!("teams-message-kind-{}", id)
                            })
                            .child(kind_label),
                    )
                })
                .child(div().flex_1())
                .when_some(message.sender_ctx_tokens.filter(|_| !own), |row, tokens| {
                    let limit = message
                        .sender_ctx_limit
                        .filter(|n| *n > 0)
                        .or_else(|| member.and_then(|m| m.context_limit_tokens));
                    let (label, _) = agent_stream::context_badge(tokens, limit, &theme);
                    let id = message.id.clone();
                    row.child(
                        div()
                            .text_size(px(10.))
                            .text_color(theme.muted_foreground)
                            .debug_selector(move || format!("teams-message-ctx-{id}"))
                            .child(label),
                    )
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .debug_selector({
                            let id = message.id.clone();
                            move || format!("teams-message-time-{id}")
                        })
                        .child(time),
                ),
        );

    let id = message.id.clone();
    let owner = panel.clone();
    let links = chat_files::bare_paths(&body);
    if let Some(card_def) = &message.card {
        let entry = model.card_entries.get(&message.id).cloned().unwrap_or_default();
        card = card.child(
            div()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .text_sm()
                .text_color(fg)
                .id(SharedString::from(format!("chat-body-{id}")))
                .debug_selector(move || format!("teams-message-full-{id}"))
                .child(cards::render_card_body(
                    message,
                    card_def,
                    &entry,
                    &model.card_inputs,
                    panel,
                    language,
                    window,
                    cx,
                )),
        );
    } else {
        let project_id = model.project_id.clone();
        let displayed_mentions = if body == message.body {
            mentions
        } else {
            chat_mentions::scan_mentions(&body, &model.members)
        };
        let markdown = chat_mentions::mentioned_markdown(&body, &displayed_mentions).into_owned();
        card = card.child(
            div()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .text_sm()
                .text_color(fg)
                .id(SharedString::from(format!("chat-body-{id}")))
                .debug_selector(move || format!("teams-message-full-{id}"))
                .child(
                    gpui_component::text::TextView::markdown(
                        SharedString::from(format!("chat-markdown-{}", message.id)),
                        markdown,
                    )
                    .selectable(true)
                    .w_full()
                    .min_w_0()
                    .on_link_click(move |url, _, window, cx| {
                        if let Some(id) = chat_mentions::member_link_id(url) {
                            let _ = owner.update(cx, |panel, cx| {
                                panel.open_chat_message_member(project_id.as_deref(), &id, window, cx);
                            });
                        } else if url.starts_with("https://")
                            || url.starts_with("http://")
                            || url.starts_with("mailto:")
                        {
                            cx.open_url(url);
                        } else if let Some(panel) = owner.upgrade() {
                            panel.update(cx, |panel, cx| panel.open_chat_path(url, cx));
                        }
                    }),
                ),
        );
    }
    let mut files = message.attachments.clone();
    for path in links {
        if !files.contains(&path) {
            files.push(path);
        }
    }
    if !files.is_empty() {
        card = card.child(chat_files::file_chips_element(&files, &message.id, false, panel));
    }

    if let Some(review) = model.joint_reviews.iter().find(|review| review.message_id == message.id) {
        card = card.child(joint_review_block(review, &model.members, cx));
    }

    if own {
        let id = message.id.clone();
        let mut footer = h_flex().justify_end().gap_1().items_center();
        if chat_undo::is_revoked(message) {
            footer = footer.child(
                div()
                    .text_xs()
                    .px_1()
                    .rounded_md()
                    .bg(theme.muted_foreground.opacity(0.18))
                    .text_color(fg)
                    .debug_selector({
                        let id = id.clone();
                        move || format!("teams-message-revoked-{id}")
                    })
                    .child("已撤销"),
            );
            if let Some(summary) = chat_undo::revoke_summary(message) {
                footer = footer.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .debug_selector({
                            let id = id.clone();
                            move || format!("teams-message-revoke-summary-{id}")
                        })
                        .child(summary),
                );
            }
            let target = message.clone();
            footer = footer.child(
                Button::new(SharedString::from(format!("restore-{id}")))
                    .xsmall()
                    .label("继续编辑")
                    .debug_selector({
                        let id = id.clone();
                        move || format!("teams-message-restore-{id}")
                    })
                    .on_click(chat_listener(
                        panel,
                        move |panel, _: &gpui::ClickEvent, window, cx| {
                            panel.restore_revoked_draft(target.clone(), window, cx);
                        },
                    )),
            );
        } else {
            if let Some((label, read, details)) = chat::receipt(message, language) {
                let mark = div()
                    .id(SharedString::from(format!("receipt-{id}")))
                    .debug_selector({
                        let id = id.clone();
                        move || format!("teams-message-receipt-{id}")
                    })
                    .text_xs()
                    .text_color(fg.opacity(0.85))
                    .when(read, |mark| {
                        mark.px_1().rounded_md().bg(theme.primary).text_color(theme.primary_foreground)
                    })
                    .when_some(details, |mark, text| {
                        mark.tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(text.clone()).build(window, cx)
                        })
                    })
                    .child(label);
                footer = footer.child(mark);
            }
            if chat_undo::can_revoke(message) {
                let target = message.clone();
                footer = footer.child(
                    Button::new(SharedString::from(format!("revoke-{id}")))
                        .xsmall()
                        .ghost()
                        .label("撤销")
                        .debug_selector({
                            let id = id.clone();
                            move || format!("teams-message-revoke-{id}")
                        })
                        .on_click(chat_listener(
                            panel,
                            move |panel, _: &gpui::ClickEvent, _, cx| {
                                panel.revoke_chat_message(target.clone(), cx);
                            },
                        )),
                );
            }
        }
        card = card.child(footer);
    }

    h_flex()
        .w_full()
        .flex_shrink_0()
        .gap_2()
        .items_start()
        .when(own, |row| row.justify_end())
        .when(!own, |row| {
            row.child(
                div()
                    .id(SharedString::from(format!("teams-avatar-{}", message.id)))
                    .flex_shrink_0()
                    .when_some(member, |avatar, member| {
                        let id = member.id.clone();
                        let message_id = message.id.clone();
                        let name = format::member_name(member);
                        let channel = format::member_channel_label(language, member);
                        let model = if member.model.is_empty() { &member.cli } else { &member.model };
                        let summary = format!("{name} · {channel} · {model}");
                        avatar
                            .debug_selector(move || format!("teams-avatar-{message_id}"))
                            .cursor_pointer()
                            .tooltip(move |window, cx| {
                                gpui_component::tooltip::Tooltip::new(summary.clone()).build(window, cx)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                chat_listener(
                                    panel,
                                    move |panel, event: &gpui::MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        panel.member_card(&id, event.position, window, cx);
                                    },
                                ),
                            )
                    })
                    .child(avatar_badge),
            )
        })
        .child(card)
        .into_any_element()
}

fn joint_review_block(
    review: &JointReview,
    members: &[Member],
    cx: &App,
) -> gpui::AnyElement {
    let theme = cx.theme();
    let id = review.message_id.clone();
    let state_id = id.clone();
    let people_id = id.clone();
    let waiting_id = id.clone();
    let dissent_id = id.clone();
    let enqueued_id = id.clone();
    let mut block = v_flex()
        .w_full()
        .gap_1()
        .p_2()
        .rounded_md()
        .border_1()
        .border_color(theme.border.opacity(0.8))
        .bg(theme.background.opacity(0.65))
        .debug_selector(move || format!("teams-joint-review-{id}"))
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .flex_wrap()
                .child(
                    div()
                        .text_xs()
                        .px_1()
                        .rounded_full()
                        .bg(theme.primary.opacity(0.15))
                        .text_color(theme.primary)
                        .child("联合处理"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .debug_selector(move || format!("teams-joint-review-state-{state_id}"))
                        .child(chat_joint::state_label(review)),
                ),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme.foreground)
                .debug_selector(move || format!("teams-joint-review-people-{people_id}"))
                .child(chat_joint::people_line(review, members)),
        );
    if let Some(waiting) = chat_joint::waiting_line(review, members) {
        block = block.child(
            div()
                .text_xs()
                .text_color(theme.warning)
                .debug_selector(move || format!("teams-joint-review-waiting-{waiting_id}"))
                .child(waiting),
        );
    }
    if let Some(dissent) = chat_joint::dissent_line(review, members) {
        block = block.child(
            div()
                .text_xs()
                .text_color(theme.danger)
                .debug_selector(move || format!("teams-joint-review-dissent-{dissent_id}"))
                .child(dissent),
        );
    }
    if let Some(enqueued) = chat_joint::enqueued_line(review) {
        block = block.child(
            div()
                .text_xs()
                .text_color(theme.success)
                .debug_selector(move || format!("teams-joint-review-enqueued-{enqueued_id}"))
                .child(enqueued),
        );
    }
    block.into_any_element()
}
