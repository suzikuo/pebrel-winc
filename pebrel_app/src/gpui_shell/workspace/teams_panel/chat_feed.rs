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

/// Minimum chat viewport width required before the sender's short model badge
/// is shown beside CTX and timestamp; narrower bubbles keep CTX + time intact.
pub(super) const MODEL_BADGE_MIN_WIDTH: f32 = 420.0;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ReplyPreview {
    pub(super) author_id: String,
    pub(super) text: String,
}

#[derive(Default, PartialEq)]
pub(super) struct ChatFeedModel {
    pub(super) project_id: Option<String>,
    pub(super) project_root: Option<PathBuf>,
    pub(super) project_wsl_distro: Option<String>,
    pub(super) thread_id: String,
    pub(super) members: Vec<Member>,
    /// Visible messages in render order (oldest first).
    pub(super) messages: Vec<TeamMessage>,
    /// Pre-quoted reply previews keyed by target message id.
    pub(super) replies: HashMap<String, ReplyPreview>,
    /// Per-card local drafts/errors/submit overrides mirrored from the panel.
    pub(super) card_entries: HashMap<String, cards::CardEntry>,
    /// Native text inputs for card feedback keyed by (message id, question id).
    pub(super) card_inputs: HashMap<(String, String), Entity<InputState>>,
    /// Joint-review records keyed by source message id through `message_id`.
    pub(super) joint_reviews: Vec<JointReview>,
    /// Manual expand/collapse overrides for the active channel keyed by message id.
    pub(super) fold_overrides: HashMap<String, bool>,
    /// Whether the current chat viewport is wide enough to display short model names.
    pub(super) show_model_badge: bool,
}

impl ChatFeedModel {
    fn hides_attachments(&self, message: &TeamMessage) -> bool {
        chat_fold::is_card_result(message)
            && !self.fold_overrides.get(&message.id).copied().unwrap_or(false)
    }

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
    thumbnails: chat_files::ThumbnailRegistry,
    // Decode completion must notify the composer independently of the cached transcript.
    pub(super) draft_thumbnails: chat_files::ThumbnailRegistry,
    #[cfg(all(test, feature = "gpui-test-support"))]
    pub(super) render_count: usize,
}

impl ChatFeed {
    pub(super) fn new(panel: gpui::WeakEntity<TeamsPanel>, scroll: gpui::ScrollHandle) -> Self {
        Self {
            panel,
            scroll,
            model: ChatFeedModel::default(),
            thumbnails: chat_files::ThumbnailRegistry::default(),
            draft_thumbnails: chat_files::ThumbnailRegistry::default(),
            #[cfg(all(test, feature = "gpui-test-support"))]
            render_count: 0,
        }
    }

    pub(super) fn model(&self) -> &ChatFeedModel {
        &self.model
    }

    pub(super) fn set_model(&mut self, model: ChatFeedModel) {
        if self.model.project_id != model.project_id
            || self.model.project_root != model.project_root
            || self.model.project_wsl_distro != model.project_wsl_distro
            || self.model.thread_id != model.thread_id
        {
            self.thumbnails.clear();
            self.draft_thumbnails.clear();
        }
        self.model = model;
    }

    #[cfg(all(test, feature = "gpui-test-support"))]
    pub(super) fn thumbnail_keys(&self) -> Vec<String> {
        self.thumbnails.keys()
    }
}

impl Render for ChatFeed {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "gpui-test-support"))]
        {
            self.render_count += 1;
        }
        if let Some(root) = &self.model.project_root {
            let images: Vec<_> = self
                .model
                .messages
                .iter()
                .filter(|message| !self.model.hides_attachments(message))
                .flat_map(|message| &message.attachments)
                .filter(|file| chat_files::is_image_attachment(file))
                .cloned()
                .collect();
            // Reconcile before resolving new tiles, including on decode completion.
            self.thumbnails.retain(
                &images,
                root,
                self.model.project_wsl_distro.as_deref(),
            );
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        // Make every message row a direct child of the tracked scroll container
        // so `ScrollHandle::scroll_to_top_of_item(index)` anchors collapses directly.
        let mut stream = div()
            .id("teams-chat-stream")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .gap_3()
            .pr_3()
            .debug_selector(|| "teams-chat-stream".to_owned());
        if self.model.messages.is_empty() {
            stream = stream.child(
                div()
                    .py_3()
                    .px_2()
                    .text_size(cx.theme().font_size * (12. / 14.))
                    .line_height(cx.theme().font_size * (16. / 14.))
                    .text_color(cx.theme().muted_foreground)
                    .debug_selector(|| "teams-messages-empty".to_owned())
                    .child(language.text(Message::WorkspaceTeamsChatEmptyStream)),
            );
        } else {
            let latest_plain_id = chat_fold::latest_plain_message_id(&self.model.messages);
            for message in &self.model.messages {
                let is_latest_plain = latest_plain_id == Some(message.id.as_str());
                stream = stream.child(chat_message_card(
                    message,
                    is_latest_plain,
                    &self.model,
                    &self.panel,
                    &self.thumbnails,
                    language,
                    window,
                    cx,
                ));
            }
            stream = stream.child(div().h(px(8.)).flex_shrink_0());
        }
        div()
            .relative()
            .size_full()
            .min_h_0()
            .child(stream)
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
    is_latest: bool,
    model: &ChatFeedModel,
    panel: &gpui::WeakEntity<TeamsPanel>,
    thumbnails: &chat_files::ThumbnailRegistry,
    language: UiLanguage,
    window: &mut Window,
    cx: &mut Context<ChatFeed>,
) -> gpui::AnyElement {
    let theme = cx.theme().clone();
    let from = participant_label(language, &model.members, &message.from_id);
    let mentions = chat_mentions::scan_mentions(&message.body, &model.members);
    let display_mentions = if message.card.is_none() { mentions } else { Vec::new() };
    let (body, display_mentions) = chat_mentions::sanitize_body(&message.body, language, display_mentions);
    let display_mentions = chat_mentions::effective_mentions(&body, display_mentions);
    // Deduplicate the header recipient: only a real routing difference stays visible.
    let reply_author = message
        .reply_to
        .as_deref()
        .and_then(|id| model.replies.get(id))
        .map(|preview| preview.author_id.as_str());
    let target = match message.to_id.trim() {
        "" | "human" | "user" | "all" => None,
        id => {
            let mentioned = display_mentions.iter().any(|mention| !mention.broadcast && mention.id == id);
            let same_author = reply_author == Some(id);
            let same_sender = message.from_id == id;
            (!mentioned && !same_author && !same_sender).then_some(id)
        },
    };
    let fold_plan = chat_fold::plan_message_fold(
        message,
        &body,
        &display_mentions,
        is_latest,
        model.fold_overrides.get(&message.id).copied(),
    );
    let kind_lower = message.kind.trim().to_ascii_lowercase();
    let show_kind = !matches!(kind_lower.as_str(), "" | "chat" | "reply");
    let kind_label = message_kind_label(language, &message.kind);
    let kind_color = if kind_lower == "decision" || kind_lower == "override" {
        theme.primary
    } else {
        super::views::message_kind_color(&theme, &message.kind)
    };
    let (time, time_tooltip) = message
        .created_at
        .as_deref()
        .map(format::message_time_display)
        .unwrap_or_default();
    let own = matches!(message.from_id.as_str(), "human" | "user");
    let member = model.members.iter().find(|m| m.id == message.from_id);
    let model_badge = (!own && model.show_model_badge)
        .then(|| member.and_then(format::short_model_badge))
        .flatten();
    // Body text stays high-contrast in both own and other bubbles.
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let bubble = crate::gpui_shell::theme::teams_persistent_surface(
        if own { theme.list_active } else { theme.secondary },
        crate::gpui_shell::theme::TEAMS_BUBBLE_MIN_ALPHA,
        cx,
    );
    let font = theme.font_size;
    let meta_size = font * (11. / 14.);
    let meta_line = font * (16. / 14.);
    let avatar_badge =
        member_identity::avatar(&message.from_id, 26.).text_size(meta_size.min(px(14.)));
    // Only tiny plain replies can use the header's intrinsic width. Never
    // give Markdown a preferred width larger than its padded content box.
    let card_message = message.card.is_some();
    let compact = !card_message
        && message.attachments.is_empty()
        && !fold_plan.is_foldable()
        && body.chars().take(5).count() <= 4
        && body.chars().all(char::is_alphanumeric);

    let target_pill = target.map(|target| {
        let selector = format!("teams-message-target-{}", message.id);
        let display_name = participant_label(language, &model.members, target);
        let label = format!("→ {display_name}");
        let tip = format!("实际投递给 {display_name}");
        let matched = model.members.iter().find(|member| member.id == target);
        let Some(_) = matched else {
            let id = format!("teams-message-target-{}", message.id);
            let selector = selector.clone();
            let tip = tip.clone();
            return div()
                .id(SharedString::from(id))
                .px_1()
                .rounded_full()
                .bg(theme.primary.opacity(0.10))
                .text_color(muted)
                .debug_selector(move || selector.clone())
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                })
                .child(label)
                .into_any_element();
        };
        let member_id = target.to_owned();
        let avatar_selector = format!("teams-message-target-avatar-{}", message.id);
        Button::new(SharedString::from(selector.clone()))
            .xsmall()
            .max_w(gpui::relative(1.))
            .text_size(meta_size)
            .rounded(px(12.))
            .custom(
                ButtonCustomVariant::new(cx)
                    .color(theme.primary.opacity(0.14))
                    .foreground(fg)
                    .hover(theme.primary.opacity(0.23))
                    .active(theme.primary.opacity(0.32)),
            )
            .debug_selector(move || selector.clone())
            .tooltip(tip)
            .child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .child(
                        div()
                            .debug_selector(move || avatar_selector.clone())
                            .child(member_identity::avatar(target, 14.0)),
                    )
                    .child(div().min_w_0().truncate().child(label)),
            )
            .on_click(chat_listener(panel, move |panel, event: &gpui::ClickEvent, window, cx| {
                cx.stop_propagation();
                let position = match event {
                    gpui::ClickEvent::Mouse(click) => click.up.position,
                    _ => window.mouse_position(),
                };
                panel.member_card(&member_id, position, window, cx);
            }))
            .into_any_element()
    });

    let mut header_left = h_flex()
        .items_center()
        .flex_wrap()
        .gap_1()
        .flex_1()
        .min_w_0()
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(font)
                .line_height(font * (20. / 14.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(fg)
                .child(from),
        );
    if let Some(pill) = target_pill {
        header_left = header_left.child(pill);
    }
    if show_kind {
        header_left = header_left.child(
            div()
                .flex_shrink_0()
                .px_1()
                .rounded_full()
                .bg(kind_color.opacity(0.12))
                .text_color(muted)
                .debug_selector({
                    let id = message.id.clone();
                    move || format!("teams-message-kind-{}", id)
                })
                .child(kind_label),
        );
    }
    let header = h_flex()
        .w_full()
        .items_center()
        .gap_1()
        .min_w_0()
        .text_size(meta_size)
        .line_height(meta_line)
        .debug_selector({
            let id = message.id.clone();
            move || format!("teams-message-header-{id}")
        })
        .child(header_left)
        .child(
            h_flex()
                .items_center()
                .gap_1()
                .min_w_0()
                .max_w(gpui::relative(1.))
                .flex_wrap()
                .flex_shrink(1.0)
                .justify_end()
                .text_color(muted)
                .when_some(model_badge, |row, (short_label, full_label)| {
                    let id = message.id.clone();
                    row.child(
                        div()
                            .id(SharedString::from(format!("teams-message-model-{id}")))
                            .min_w_0()
                            .flex_shrink(1.0)
                            .max_w(px(140.))
                            .truncate()
                            .whitespace_nowrap()
                            .tooltip(move |window, cx| {
                                gpui_component::tooltip::Tooltip::new(full_label.clone())
                                    .build(window, cx)
                            })
                            .debug_selector(move || format!("teams-message-model-{id}"))
                            .child(short_label),
                    )
                })
                .when_some(message.sender_ctx_tokens.filter(|_| !own), |row, tokens| {
                    let limit = message
                        .sender_ctx_limit
                        .filter(|n| *n > 0)
                        .or_else(|| member.and_then(|m| m.context_limit_tokens));
                    let (label, color) = agent_stream::context_badge(tokens, limit, &theme);
                    let id = message.id.clone();
                    row.child(
                        div()
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_color(color)
                            .debug_selector(move || format!("teams-message-ctx-{id}"))
                            .child(label),
                    )
                })
                .child(
                    div()
                        .id(SharedString::from(format!("teams-message-time-{}", message.id)))
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .when(!time_tooltip.is_empty(), |el| {
                            el.tooltip(move |window, cx| {
                                gpui_component::tooltip::Tooltip::new(time_tooltip.clone())
                                    .build(window, cx)
                            })
                        })
                        .debug_selector({
                            let id = message.id.clone();
                            move || format!("teams-message-time-{id}")
                        })
                        .child(time),
                ),
        );

    let quote_card = message.reply_to.as_deref().map(|target_id| {
        let line = model
            .replies
            .get(target_id)
            .map(|preview| preview.text.clone())
            .unwrap_or_else(|| format!("↩ 回复 {target_id}"));
        let target = target_id.to_owned();
        let selector = format!("teams-message-reply-quote-{}", message.id);
        let tip = format!("跳转到原消息：{line}");
        let aria = line.clone();
        div()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone())
            .w_full()
            .min_w_0()
            .pl_2()
            .pr_2()
            .py_1()
            .border_l_2()
            .border_color(theme.primary)
            .rounded_r_md()
            .bg(theme.foreground.opacity(0.05))
            .text_size(meta_size)
            .line_height(meta_line)
            .text_color(muted)
            .truncate()
            .cursor_pointer()
            .aria_label(aria)
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
            })
            .on_mouse_down(
                MouseButton::Left,
                chat_listener(panel, move |panel, _, _, cx| {
                    cx.stop_propagation();
                    panel.jump_to_reply_target(&target, cx);
                }),
            )
            .child(line)
    });

    let mut card = v_flex()
        .id(SharedString::from(format!("teams-message-row-{}", message.id)))
        .gap(px(7.))
        .px_3()
        .py_2()
        .rounded_lg()
        .max_w(if card_message { gpui::relative(0.9) } else { gpui::relative(0.78) })
        .when(!compact, |card| card.flex_1())
        .min_w_0()
        .bg(bubble)
        .text_color(fg)
        .text_size(font)
        .line_height(font * (22. / 14.))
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
        .debug_selector({
            let id = message.id.clone();
            move || format!("teams-message-{}", id)
        })
        .child(header)
        .when_some(quote_card, |card, quote| card.child(quote));

    let id = message.id.clone();
    let owner = panel.clone();
    let thread_id = if model.thread_id.is_empty() {
        if message.thread_id.trim().is_empty() { "general".to_owned() } else { message.thread_id.clone() }
    } else {
        model.thread_id.clone()
    };
    let collapsed_card_result = model.hides_attachments(message);
    let links = if collapsed_card_result {
        Vec::new()
    } else {
        chat_files::bare_paths(&body)
    };
    if let Some(card_def) = &message.card {
        let entry = model.card_entries.get(&message.id).cloned().unwrap_or_default();
        card = card.child(
            div()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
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
        match fold_plan {
            chat_fold::FoldPlan::None => {
                let markdown = chat_mentions::mentioned_markdown(&body, &display_mentions).into_owned();
                card = card.child(if simple_inline_mentions(&body, &display_mentions) {
                    render_mention_flow(
                        &id,
                        &body,
                        &display_mentions,
                        model,
                        panel,
                        fg,
                        cx,
                    )
                } else {
                    render_markdown_body(
                        &id,
                        format!("chat-markdown-{id}"),
                        markdown,
                        format!("teams-message-full-{id}"),
                        owner,
                        fg,
                    )
                });
            },
            chat_fold::FoldPlan::CardResult { expanded: false } => {
                let label = language.text(Message::WorkspaceTeamsChatCardResultExpand).to_owned();
                let selector = format!("teams-message-collapsed-{id}");
                card = card.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .debug_selector(move || selector.clone())
                        .child(fold_toggle_button(
                            &id,
                            label,
                            true,
                            model.project_id.clone(),
                            thread_id.clone(),
                            panel,
                        )),
                );
            },
            chat_fold::FoldPlan::CardResult { expanded: true } => {
                let markdown = chat_mentions::mentioned_markdown(&body, &display_mentions).into_owned();
                card = card
                    .child(render_markdown_body(
                        &id,
                        format!("chat-markdown-{id}-full"),
                        markdown,
                        format!("teams-message-full-{id}"),
                        owner,
                        fg,
                    ))
                    .child(
                        h_flex().w_full().justify_start().child(fold_toggle_button(
                            &id,
                            language.text(Message::WorkspaceTeamsChatMessageCollapse).to_owned(),
                            false,
                            model.project_id.clone(),
                            thread_id.clone(),
                            panel,
                        )),
                    );
            },
            chat_fold::FoldPlan::LongText { expanded: false, cut_end, suffix, remaining_lines } => {
                let preview_mentions: Vec<_> = display_mentions
                    .into_iter()
                    .filter(|mention| mention.span.end <= cut_end)
                    .collect();
                let mut markdown = chat_mentions::mentioned_markdown(&body[..cut_end], &preview_mentions)
                    .into_owned();
                markdown.push_str(&suffix);
                let expand_label = language.format(
                    Message::WorkspaceTeamsChatMessageExpandMore,
                    &[("count", &remaining_lines.to_string())],
                );
                card = card
                    .child(render_markdown_body(
                        &id,
                        format!("chat-markdown-{id}-fold"),
                        markdown,
                        format!("teams-message-collapsed-{id}"),
                        owner,
                        fg,
                    ))
                    .child(
                        h_flex().w_full().justify_start().child(fold_toggle_button(
                            &id,
                            expand_label,
                            true,
                            model.project_id.clone(),
                            thread_id.clone(),
                            panel,
                        )),
                    );
            },
            chat_fold::FoldPlan::LongText { expanded: true, .. } => {
                let markdown = chat_mentions::mentioned_markdown(&body, &display_mentions).into_owned();
                card = card
                    .child(render_markdown_body(
                        &id,
                        format!("chat-markdown-{id}-full"),
                        markdown,
                        format!("teams-message-full-{id}"),
                        owner,
                        fg,
                    ))
                    .child(
                        h_flex().w_full().justify_start().child(fold_toggle_button(
                            &id,
                            language.text(Message::WorkspaceTeamsChatMessageCollapse).to_owned(),
                            false,
                            model.project_id.clone(),
                            thread_id.clone(),
                            panel,
                        )),
                    );
            },
        }
    }
    if !collapsed_card_result {
        let mut files = message.attachments.clone();
        for path in links {
            if !files.contains(&path) {
                files.push(path);
            }
        }
        if !files.is_empty()
            && let Some(project_id) = model.project_id.as_deref()
            && let Some(root) = model.project_root.as_deref()
        {
            let id = message.id.clone();
            card = card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .debug_selector(move || format!("teams-message-files-{id}"))
                    .child(attachment_tiles(
                        &files,
                        (project_id, root, model.project_wsl_distro.as_deref()),
                        AttachmentLocation::Message {
                            id: &message.id,
                            attachment_count: message.attachments.len(),
                        },
                        thumbnails,
                        panel,
                        cx,
                    )),
            );
        }
    }

    if let Some(review) = model.joint_reviews.iter().find(|review| review.message_id == message.id) {
        card = card.child(joint_review_block(review, &model.members, cx));
    }

    if own {
        let id = message.id.clone();
        let mut footer = h_flex().justify_end().gap_1().items_center().flex_wrap()
            .text_size(meta_size).line_height(meta_line);
        if chat_undo::is_revoked(message) {
            footer = footer.child(
                div()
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

#[derive(Clone, Copy)]
pub(super) enum AttachmentLocation<'a> {
    Message { id: &'a str, attachment_count: usize },
    Draft { thread: &'a str, sending: bool },
}

pub(super) fn attachment_tiles<T: 'static>(
    files: &[String],
    (project_id, root, wsl_distro): (&str, &Path, Option<&str>),
    location: AttachmentLocation<'_>,
    thumbnails: &chat_files::ThumbnailRegistry,
    panel: &gpui::WeakEntity<TeamsPanel>,
    cx: &mut Context<T>,
) -> gpui::AnyElement {
    let (key, inline_count, height, max_width) = match location {
        AttachmentLocation::Message { id, attachment_count } => (id, attachment_count, 96., 144.),
        AttachmentLocation::Draft { .. } => ("draft", files.len(), 44., 72.),
    };
    let mut row = h_flex().w_full().min_w_0().flex_wrap().gap_1().items_center();
    // Every image of this message/draft opens in the same lightbox gallery.
    let image_paths: Vec<PathBuf> = files
        .iter()
        .filter(|file| chat_files::is_image_attachment(file))
        .filter_map(|file| chat_files::attachment_path(file, root, wsl_distro))
        .collect();
    for (index, file) in files.iter().enumerate() {
        let is_image = chat_files::is_image_attachment(file);
        let name = Path::new(file)
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or(std::borrow::Cow::Borrowed(file));
        let open = file.clone();
        let bound_project = project_id.to_owned();
        let id = format!("{key}-{index}");
        let image_position = is_image.then(|| {
            chat_files::attachment_path(file, root, wsl_distro)
                .and_then(|path| image_paths.iter().position(|candidate| *candidate == path))
        }).flatten();
        let gallery = image_paths.clone();
        let button = Button::new(SharedString::from(format!("file-{id}")))
            .small()
            .min_w_0()
            .flex_shrink(1.)
            .tooltip(name.to_string())
            .aria_label(format!("打开 {name}"))
            .on_click(chat_listener(panel, move |panel, _, window, cx| {
                if panel.data.project.as_ref().is_some_and(|project| project.id == bound_project) {
                    if let Some(position) = image_position {
                        panel.open_image_lightbox(&bound_project, gallery.clone(), position, window, cx);
                    } else {
                        panel.open_chat_path(&open, cx);
                    }
                }
            }));
        // Bare paths retain their existing click-to-open behavior.
        let thumbnail = (index < inline_count && is_image)
            .then(|| thumbnails.resolve(file, root, wsl_distro, cx));
        let icon = if is_image { "▧" } else { "↗" };
        let file_label = || div().min_w_0().truncate().child(format!("{icon} {name}"));
        let button = button.max_w(gpui::relative(1.));
        let tile = match thumbnail {
            Some(chat_files::ThumbnailState::Ready(thumbnail)) => {
                let selector = format!("teams-attachment-thumbnail-{id}");
                button
                    .ghost()
                    .px_0()
                    .py_0()
                    .h(px(height))
                    .w(px(max_width))
                    .debug_selector(move || selector.clone())
                    .child(gpui::img(thumbnail.image.clone())
                        .size_full()
                        .object_fit(gpui::ObjectFit::Contain)
                        .rounded_md())
            },
            Some(chat_files::ThumbnailState::Loading) => {
                // Reserve the thumbnail's space so decode completion cannot push the tail down.
                button.h(px(height)).w(px(max_width)).child(file_label())
            },
            Some(chat_files::ThumbnailState::Failed) | None => {
                let selector = format!("teams-attachment-file-{id}");
                button.debug_selector(move || selector.clone()).child(file_label())
            },
        };
        let mut item = h_flex().min_w_0().max_w(gpui::relative(1.)).gap_1().child(tile);
        if let AttachmentLocation::Draft { thread, sending } = location {
            let remove = file.clone();
            let draft_key = (project_id.to_owned(), thread.to_owned());
            let selector = format!("remove-file-{index}");
            let remove_button = Button::new(SharedString::from(selector.clone()))
                .small()
                .ghost()
                .flex_shrink_0()
                .disabled(sending)
                .label("×")
                .aria_label(format!("移除 {name}"))
                .debug_selector(move || selector.clone())
                .on_click(chat_listener(panel, move |panel, _, _, cx| {
                    if !panel.chat_sending && panel.draft_key().as_ref() == Some(&draft_key) {
                        panel.remove_draft_file(&remove, cx);
                    }
                }));
            item = item.child(remove_button);
        }
        row = row.child(item);
    }
    row.into_any_element()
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
        .text_size(theme.font_size * (12. / 14.))
        .line_height(theme.font_size * (16. / 14.))
        .bg(crate::gpui_shell::theme::teams_persistent_surface(
            theme.group_box,
            crate::gpui_shell::theme::TEAMS_JOINT_CARD_MIN_ALPHA,
            cx,
        ))
        .text_color(theme.group_box_foreground)
        .debug_selector(move || format!("teams-joint-review-{id}"))
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .flex_wrap()
                .child(
                    div()
                        .px_1()
                        .rounded_full()
                        .bg(theme.list_active)
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child("联合处理"),
                )
                .child(
                    div()
                        .debug_selector(move || format!("teams-joint-review-state-{state_id}"))
                        .child(chat_joint::state_label(review)),
                ),
        )
        .child(
            div()
                .debug_selector(move || format!("teams-joint-review-people-{people_id}"))
                .child(chat_joint::people_line(review, members)),
        );
    if let Some(waiting) = chat_joint::waiting_line(review, members) {
        block = block.child(
            div()
                .debug_selector(move || format!("teams-joint-review-waiting-{waiting_id}"))
                .child(waiting),
        );
    }
    if let Some(dissent) = chat_joint::dissent_line(review, members) {
        block = block.child(
            div()
                .debug_selector(move || format!("teams-joint-review-dissent-{dissent_id}"))
                .child(dissent),
        );
    }
    if let Some(enqueued) = chat_joint::enqueued_line(review) {
        block = block.child(
            div()
                .debug_selector(move || format!("teams-joint-review-enqueued-{enqueued_id}"))
                .child(enqueued),
        );
    }
    block.into_any_element()
}

fn simple_inline_mentions(body: &str, mentions: &[chat_mentions::Mention<'_>]) -> bool {
    let trimmed = body.trim_start();
    !body.contains('\n')
        && !trimmed.starts_with("- ")
        && !trimmed.starts_with("+ ")
        && !trimmed.starts_with("> ")
        && !body.chars().any(|ch| {
            matches!(
                ch,
                '`' | '*' | '_' | '#' | '>' | '[' | ']' | '(' | ')' | '|' | '~' | '<' | '\\'
            )
        })
        && !body.contains("http://")
        && !body.contains("https://")
        && mentions.iter().any(|mention| !mention.broadcast)
}

/// Plain text runs inside the simple inline mention flow stay selectable
/// TextView markdown segments, so drag selection and Ctrl/Cmd+C keep working
/// next to the avatar chips. Each segment is a single paragraph; paragraph gap
/// is removed so the flex-wrap row keeps one consistent line height.
fn mention_text_segment(message_id: &str, segment: usize, text: String) -> gpui::AnyElement {
    let selector = format!("teams-mention-text-{message_id}-{segment}");
    let markdown_id = SharedString::from(format!("chat-mention-seg-{message_id}-{segment}"));
    div()
        .debug_selector(move || selector.clone())
        .min_w_0()
        .child(
            gpui_component::text::TextView::markdown(markdown_id, text)
                .selectable(true)
                .style(
                    gpui_component::text::TextViewStyle::default()
                        .paragraph_gap(gpui::rems(0.)),
                )
                .min_w_0(),
        )
        .into_any_element()
}

/// Compact inline flow used for simple single-paragraph messages that contain
/// verified member mentions. TextView has no inline custom node renderer, so
/// this fallback keeps mention chips with mini avatars while plain text runs
/// remain selectable TextView segments; complex Markdown and folded long
/// messages stay on the full TextView pipeline.
fn render_mention_flow(
    message_id: &str,
    body: &str,
    mentions: &[chat_mentions::Mention<'_>],
    model: &ChatFeedModel,
    panel: &gpui::WeakEntity<TeamsPanel>,
    fg: gpui::Hsla,
    cx: &mut Context<ChatFeed>,
) -> gpui::AnyElement {
    let theme = cx.theme().clone();
    let mut children: Vec<gpui::AnyElement> = Vec::new();
    let mut cursor = 0;
    let mut segment = 0usize;
    for (index, mention) in mentions.iter().enumerate() {
        if mention.span.start > cursor {
            children.push(mention_text_segment(
                message_id,
                segment,
                body[cursor..mention.span.start].to_owned(),
            ));
            segment += 1;
        }
        let label = body[mention.span.clone()].to_owned();
        if mention.broadcast {
            children.push(
                div()
                    .px_1()
                    .rounded_full()
                    .bg(theme.primary.opacity(0.12))
                    .text_color(fg)
                    .debug_selector({
                        let selector = format!("teams-mention-chip-{message_id}-{index}");
                        move || selector.clone()
                    })
                    .child(label)
                    .into_any_element(),
            );
        } else if model.members.iter().any(|member| member.id == mention.id) {
            let member_id = mention.id.to_owned();
            let chip_selector = format!("teams-mention-chip-{message_id}-{index}");
            let avatar_selector = format!("teams-mention-avatar-{message_id}-{index}");
            children.push(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .px_1()
                    .rounded_full()
                    .bg(theme.primary.opacity(0.14))
                    .text_color(fg)
                    .cursor_pointer()
                    .debug_selector(move || chip_selector.clone())
                    .child(
                        div()
                            .debug_selector(move || avatar_selector.clone())
                            .child(member_identity::avatar(&member_id, 14.0)),
                    )
                    .child(div().min_w_0().truncate().child(label))
                    .on_mouse_down(
                        MouseButton::Left,
                        chat_listener(panel, move |panel, event: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            panel.member_card(&member_id, event.position, window, cx);
                        }),
                    )
                    .into_any_element(),
            );
        } else {
            children.push(mention_text_segment(message_id, segment, label));
            segment += 1;
        }
        cursor = mention.span.end;
    }
    if cursor < body.len() {
        children.push(mention_text_segment(
            message_id,
            segment,
            body[cursor..].to_owned(),
        ));
    }
    h_flex()
        .id(SharedString::from(format!("chat-body-{message_id}")))
        .debug_selector({
            let selector = format!("teams-message-full-{message_id}");
            move || selector.clone()
        })
        .w_full()
        .min_w_0()
        .flex_wrap()
        .items_center()
        .gap_x_1()
        .gap_y_0p5()
        .text_color(fg)
        .children(children)
        .into_any_element()
}

fn render_markdown_body(
    id: &str,
    markdown_id: String,
    markdown: String,
    selector: String,
    owner: gpui::WeakEntity<TeamsPanel>,
    fg: gpui::Hsla,
) -> gpui::AnyElement {
    div()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .text_color(fg)
        .id(SharedString::from(format!("chat-body-{id}")))
        .debug_selector(move || selector.clone())
        .child(
            gpui_component::text::TextView::markdown(SharedString::from(markdown_id), markdown)
                .selectable(true)
                .w_full()
                .min_w_0()
                .on_link_click(move |url, event, window, cx| {
                    if let Some(id) = chat_mentions::member_link_id(url) {
                        let position = match event {
                            gpui::ClickEvent::Mouse(click) => click.up.position,
                            _ => window.mouse_position(),
                        };
                        let _ = owner.update(cx, |panel, cx| {
                            panel.member_card(&id, position, window, cx);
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
        )
        .into_any_element()
}

fn fold_toggle_button(
    message_id: &str,
    label: String,
    next_expanded: bool,
    project_id: Option<String>,
    thread_id: String,
    panel: &gpui::WeakEntity<TeamsPanel>,
) -> gpui::AnyElement {
    let selector = format!("teams-message-fold-toggle-{message_id}");
    let id = message_id.to_owned();
    Button::new(SharedString::from(format!("fold-{message_id}")))
        .xsmall()
        .ghost()
        .label(label)
        .debug_selector(move || selector.clone())
        .on_click(chat_listener(panel, move |panel, _, _, cx| {
            panel.toggle_message_fold(
                project_id.clone(),
                thread_id.clone(),
                id.clone(),
                next_expanded,
                cx,
            );
        }))
        .into_any_element()
}
