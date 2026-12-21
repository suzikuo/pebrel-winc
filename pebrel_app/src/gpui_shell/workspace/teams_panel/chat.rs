//! Shared discussion directory, conversation and composer for both Teams surfaces.

use super::*;
use crate::i18n::UiLanguage;
use crate::teams::{ThreadInfo, ThreadProtocol};

const CHAT_STREAM_LIMIT: usize = 50;

struct ResizeComposer(std::cell::Cell<Option<f32>>);

impl gpui::Render for ResizeComposer {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

pub(super) fn receipt(
    message: &TeamMessage,
    language: UiLanguage,
) -> Option<(String, bool, Option<String>)> {
    let read = language.text(Message::WorkspaceTeamsChatRead);
    let unread = language.text(Message::WorkspaceTeamsChatUnread);
    if message.to_id == "all" {
        let statuses: std::collections::BTreeMap<String, String> =
            serde_json::from_str(message.receipts_json.as_deref()?).ok()?;
        let total = statuses.len();
        if total == 0 {
            return None;
        }
        let mut seen = Vec::new();
        let mut pending = Vec::new();
        for (member, status) in statuses {
            if matches!(status.as_str(), "seen" | "acked") {
                seen.push(member);
            } else {
                pending.push(member);
            }
        }
        let details = format!("{read}  {}\n{unread}  {}", seen.join(", "), pending.join(", "));
        return Some((format!("{read} {}/{total}", seen.len()), pending.is_empty(), Some(details)));
    }
    match message.status.as_str() {
        "queued" => Some((unread.into(), false, None)),
        "delivered" => {
            Some((language.text(Message::WorkspaceTeamsChatDelivered).into(), false, None))
        },
        "seen" | "acked" => Some((format!("{read} ✓"), true, None)),
        _ => None,
    }
}

#[test]
fn receipt_labels_follow_inbox_status_and_broadcast_members() {
    for (status, label) in
        [("queued", "未读"), ("delivered", "已送达"), ("seen", "已读 ✓"), ("acked", "已读 ✓")]
    {
        let message: TeamMessage =
            serde_json::from_value(serde_json::json!({ "status": status, "to_id": "pm" })).unwrap();
        assert_eq!(receipt(&message, UiLanguage::ZhCn).unwrap().0, label);
    }
    let group = TeamMessage {
        to_id: "all".into(),
        receipts_json: Some(r#"{"pm":"seen","dev":"delivered"}"#.into()),
        ..Default::default()
    };
    let (label, complete, tip) = receipt(&group, UiLanguage::ZhCn).unwrap();
    assert_eq!(label, "已读 1/2");
    assert!(!complete);
    assert_eq!(tip.unwrap(), "已读  pm\n未读  dev");
}

fn single_line_preview(body: &str) -> String {
    body.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn discussion_preview_collapses_multiline_messages() {
    let thread = ThreadInfo {
        last_message_preview: Some("第一段\n\n第二段\r\n第三段".into()),
        ..Default::default()
    };
    let preview = single_line_preview(thread.last_message_preview.as_deref().unwrap());
    assert_eq!(preview, "第一段 第二段 第三段");
}

pub(super) fn quote(sender: &str, body: &str) -> String {
    let line = single_line_preview(body);
    let mut chars = line.chars();
    let preview: String = chars.by_ref().take(40).collect();
    let suffix = if chars.next().is_some() { "…" } else { "" };
    format!("↩ 回复 {sender}：{preview}{suffix}")
}

fn mention_prefix(text: &str, cursor: usize) -> Option<&str> {
    let (before, prefix) = text.get(..cursor)?.rsplit_once('@')?;
    if before.ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        || prefix.contains(char::is_whitespace)
    {
        return None;
    }
    Some(prefix)
}

#[derive(Default, PartialEq)]
pub(super) struct DraftState {
    pub(super) has_text: bool,
    candidates: Vec<String>,
    mentioned: Vec<String>,
}

impl TeamsPanel {
    pub(super) fn reset_chat_input(&mut self) {
        self.chat_input = None;
        self.chat_draft = DraftState::default();
        self.mention_index = 0;
    }

    pub(super) fn draft_state(&self, cx: &Context<Self>) -> DraftState {
        let Some(input) = &self.chat_input else { return DraftState::default() };
        let text = input.read(cx).value();
        let mut draft = DraftState { has_text: !text.trim().is_empty(), ..Default::default() };
        if text.contains('@') {
            draft.candidates = self.mentions(cx);
            draft.mentioned = self
                .chat_targets()
                .filter(|member| {
                    text.split_whitespace()
                        .any(|word| word.strip_prefix('@') == Some(member.id.as_str()))
                })
                .map(|member| member.id.clone())
                .collect();
        }
        draft
    }

    pub(super) fn mentions(&self, cx: &Context<Self>) -> Vec<String> {
        let Some(input) = &self.chat_input else { return vec![] };
        let state = input.read(cx);
        let text = state.value();
        let Some(prefix) = mention_prefix(&text, state.cursor()) else { return vec![] };
        self.chat_targets()
            .filter(|m| m.id.starts_with(prefix) || m.role.starts_with(prefix))
            .map(|m| m.id.clone())
            .collect()
    }

    pub(super) fn insert_mention(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = &self.chat_input else { return };
        input.update(cx, |state, cx| {
            let end = state.cursor();
            let text = state.value();
            if let Some(prefix) = mention_prefix(&text, end) {
                state.set_selected_range(end - prefix.len()..end, cx);
                state.replace(format!("{id} "), window, cx);
                state.focus(window, cx);
            }
        });
        self.mention_index = 0;
        cx.notify();
    }

    pub(super) fn message_menu(
        &mut self,
        message: TeamMessage,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.entity().downgrade();
        let sender = participant_label(
            crate::gpui_shell::config::ui_language(cx),
            &self.data.members,
            &message.from_id,
        );
        let recipient = self.chat_targets().find(|m| m.id == message.from_id).map(|m| m.id.clone());
        let menu = PopupMenu::build(window, cx, move |mut menu, _, _| {
            for (action, label) in [("reply", "引用回复"), ("copy", "复制内容")] {
                let owner = owner.clone();
                let reply = (message.id.clone(), quote(&sender, &message.body));
                let recipient = recipient.clone();
                let body = message.body.clone();
                menu = menu.item(
                    PopupMenuItem::element(move |_, _| {
                        div().debug_selector(move || format!("teams-chat-{action}")).child(label)
                    })
                    .on_click(move |_, window, cx| {
                        if let Some(panel) = owner.upgrade() {
                            panel.update(cx, |panel, cx| {
                                panel.member_menu = None;
                                if action == "reply" {
                                    panel.reply = Some(reply.clone());
                                    if let Some(input) = &panel.chat_input {
                                        input.update(cx, |state, cx| {
                                            if let Some(id) = &recipient {
                                                let draft = state.value();
                                                if !draft.starts_with(&format!("@{id} ")) {
                                                    state.set_value(
                                                        format!("@{id} {draft}"),
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            }
                                            state.focus(window, cx);
                                        });
                                    }
                                } else {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        body.clone(),
                                    ));
                                }
                                cx.notify();
                            });
                        }
                    }),
                );
            }
            menu
        });
        self.show_context_menu(menu, position, window, cx);
    }

    pub(super) fn open_member_output(
        &mut self,
        member: &Member,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if format::member_channel(member) != "terminal" {
            self.open_agent_stream(member.id.clone(), member.pane_id, window, cx);
        } else if let Some(pane) = member.pane_id {
            self.request_focus(pane, member.window_id, cx);
        } else {
            self.feedback_warn("该成员没有在线终端".into(), cx);
        }
        cx.notify();
    }

    pub(super) fn member_card(
        &mut self,
        id: &str,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(member) = self.data.members.iter().find(|m| m.id == id) else { return };
        let language = crate::gpui_shell::config::ui_language(cx);
        let name = format::member_name(member);
        let model = if member.model.is_empty() { "默认模型" } else { &member.model };
        let status =
            station_state_label(language, station_state(member, &self.data.approval_config));
        let detail = format!("{model} · {} · {status}", member_channel_label(language, member));
        let job = self
            .job_title(member)
            .or(member.current_job_id.as_deref())
            .unwrap_or("暂无任务")
            .to_owned();
        let owner = cx.entity().downgrade();
        let avatar_id = member.id.clone();
        let member = member.clone();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            menu.item(PopupMenuItem::element(move |_, _| {
                v_flex()
                    .gap_1()
                    .text_xs()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(member_identity::avatar(&avatar_id, 26.0))
                            .child(name.clone()),
                    )
                    .child(detail.clone())
                    .child(div().truncate().child(job.clone()))
            }))
            .item(
                PopupMenuItem::element(|_, _| {
                    div()
                        .debug_selector(|| "teams-member-output".into())
                        .child("进入内部消息 / 查看输出")
                })
                .on_click(move |_, window, cx| {
                    if let Some(panel) = owner.upgrade() {
                        panel.update(cx, |panel, cx| {
                            panel.member_menu = None;
                            panel.open_member_output(&member, window, cx);
                        });
                    }
                }),
            )
        });
        self.show_context_menu(menu, position, window, cx);
    }

    pub(super) fn approval_banner(
        &self,
        approval: &Approval,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let detail = approval
            .command
            .as_deref()
            .or(approval.summary_zh.as_deref())
            .or(approval.target_path.as_deref())
            .unwrap_or(&approval.id);
        let label = format!(
            "{} 待审批 · {} {}",
            approval.member_id.as_deref().unwrap_or_default(),
            approval.risk,
            detail
        );
        let mut row = h_flex()
            .gap_1()
            .p_1()
            .rounded_md()
            .bg(cx.theme().warning.opacity(0.15))
            .debug_selector(|| "teams-approval-banner".into())
            .child(
                div()
                    .id(SharedString::from(format!("approval-info-{}", approval.id)))
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .truncate()
                    .child(label.clone())
                    .tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(label.clone()).build(window, cx)
                    }),
            );
        for (decision, text) in
            [(ApprovalDecision::Allow, "允许"), (ApprovalDecision::Deny, "拒绝")]
        {
            let key = (approval.project_id.clone(), approval.id.clone());
            row = row.child(
                Button::new(SharedString::from(format!("{text}-{}", approval.id)))
                    .small()
                    .label(text)
                    .disabled(
                        self.deciding.contains(&key) || !self.online || self.endpoint.is_none(),
                    )
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.decide(key.0.clone(), key.1.clone(), decision, cx)
                    })),
            );
        }
        row.into_any_element()
    }
    pub(super) fn active_thread_id(&self) -> String {
        let current = self.selected_thread_id.trim();
        if current.is_empty() || current == "general" {
            return "general".to_owned();
        }
        if self.data.threads.iter().any(|thread| thread.id == current) {
            current.to_owned()
        } else {
            "general".to_owned()
        }
    }

    pub(super) fn available_threads(&self) -> Vec<ThreadInfo> {
        let mut list = self.data.threads.clone();
        list.sort_by(|left, right| {
            let left_rank = thread_sort_rank(left, self.protocol_for_thread(&left.id));
            let right_rank = thread_sort_rank(right, self.protocol_for_thread(&right.id));
            left_rank
                .cmp(&right_rank)
                .then_with(|| {
                    right
                        .last_activity_at
                        .as_ref()
                        .or(right.updated_at.as_ref())
                        .cmp(&left.last_activity_at.as_ref().or(left.updated_at.as_ref()))
                })
                .then_with(|| left.id.cmp(&right.id))
        });
        list
    }

    pub(super) fn protocol_for_thread(&self, thread_id: &str) -> Option<&ThreadProtocol> {
        self.data.protocols.iter().find(|protocol| protocol.thread_id == thread_id)
    }

    pub(super) fn select_thread(&mut self, thread_id: String, cx: &mut Context<'_, Self>) {
        let was_anchored = self.chat_anchor_rowid.is_some();
        self.in_conversation = true;
        self.pending_chat_bottom = true;
        self.chat_read_tail = None;
        self.chat_read_inflight = None;
        self.chat_read_retry_pending = false;
        self.chat_anchor_rowid = None;
        self.chat_anchor_scroll_pending = false;
        self.pending_reminder_jump = None;
        cx.notify();
        if self.selected_thread_id == thread_id {
            // Re-selecting the open channel returns from an anchored first-unread
            // page to the newest messages.
            if was_anchored {
                self.start_fetch(cx);
            }
            return;
        }
        self.stash_current_draft(cx);
        self.chat_files.clear();
        self.selected_thread_id = thread_id.clone();
        self.remember_channel();
        let draft = self
            .data
            .project
            .as_ref()
            .map(|project| project.id.clone())
            .and_then(|project_id| self.drafts.get(&(project_id, thread_id)).cloned())
            .unwrap_or_default();
        self.pending_draft_restore = Some(draft);
        self.reply = None;
        self.mention_index = 0;
        self.sync_chat_feed(cx);
        self.start_fetch(cx);
    }

    /// Rebuilds the cached transcript from current snapshot state. Returns
    /// whether the feed changed; callers outside a draw get a notified feed.
    pub(super) fn sync_chat_feed(&mut self, cx: &mut Context<'_, Self>) -> bool {
        let model = self.chat_feed_model(crate::gpui_shell::config::ui_language(cx));
        let feed = self.ensure_chat_feed(cx);
        let changed = feed.read(cx).model() != &model;
        if changed {
            self.chat_feed_dirty = true;
            feed.update(cx, |feed, cx| {
                feed.set_model(model);
                cx.notify();
            });
        }
        changed
    }

    fn chat_feed_model(
        &self,
        language: crate::i18n::UiLanguage,
    ) -> super::chat_feed::ChatFeedModel {
        let id = self.active_thread_id();
        let limit = if self.chat_anchor_rowid.is_some() {
            CHAT_STREAM_LIMIT + 10
        } else {
            CHAT_STREAM_LIMIT
        };
        let mut messages: Vec<TeamMessage> = self
            .messages(&id)
            .rev()
            .filter(|m| !format::is_noise_message(m, language))
            .take(limit)
            .cloned()
            .collect();
        messages.reverse();
        let mut replies = std::collections::HashMap::new();
        for message in &messages {
            let Some(target) = message.reply_to.as_deref() else {
                continue;
            };
            if let Some(source) = self.messages(&id).find(|m| m.id == target) {
                replies.insert(
                    target.to_owned(),
                    quote(
                        &participant_label(language, &self.data.members, &source.from_id),
                        &source.body,
                    ),
                );
            }
        }
        super::chat_feed::ChatFeedModel {
            members: self.data.members.clone(),
            messages,
            replies,
            card_entries: self.card_ui.entries.clone(),
            card_inputs: self.card_ui.inputs.clone(),
        }
    }

    fn ensure_chat_feed(
        &mut self,
        cx: &mut Context<'_, Self>,
    ) -> gpui::Entity<super::chat_feed::ChatFeed> {
        if let Some(feed) = &self.chat_feed {
            return feed.clone();
        }
        let weak = cx.entity().downgrade();
        let scroll = self.chat_scroll.clone();
        let feed = cx.new(|_| super::chat_feed::ChatFeed::new(weak, scroll));
        self.chat_feed = Some(feed.clone());
        feed
    }

    #[cfg(all(test, feature = "gpui-test-support"))]
    pub(in crate::gpui_shell) fn feed_render_count(&self, cx: &App) -> usize {
        self.chat_feed.as_ref().map(|feed| feed.read(cx).render_count).unwrap_or(0)
    }

    fn messages<'a>(&'a self, id: &'a str) -> impl DoubleEndedIterator<Item = &'a TeamMessage> {
        let source = if self.data.active_thread_id.as_deref() == Some(id)
            && !self.data.thread_messages.is_empty()
        {
            &self.data.thread_messages
        } else {
            &self.data.recent_messages
        };
        source
            .iter()
            .filter(move |m| m.thread_id == id || (id == "general" && m.thread_id.is_empty()))
    }

    pub(super) fn chat_placeholder(&self) -> String {
        let id = self.active_thread_id();
        let thread = self.data.threads.iter().find(|t| t.id == id);
        let target = thread.and_then(|t| t.default_target_id.as_deref());
        let last =
            self.messages(&id).rev().find(|m| m.from_id != "human").map(|m| m.from_id.as_str());
        let moderator = self.protocol_for_thread(&id).and_then(|p| p.moderator.as_deref());
        let roster =
            thread.filter(|_| id != "general").map(|t| t.members.as_slice()).unwrap_or_default();
        let online = || {
            self.chat_targets().filter(|m| {
                !matches!(
                    station_state(m, &self.data.approval_config),
                    StationState::OfflineOrLeave
                ) && (m.pane_id.is_some() || format::member_channel(m) != "terminal")
            })
        };
        if let Some(pin) = thread.and_then(|t| t.pinned_target_id.as_ref())
            && let Some(m) = online().find(|m| &m.id == pin)
        {
            return format!("发给 {}（已固定，输入 @ 切换）", format::member_name(m));
        }
        let member = target
            .and_then(|id| online().find(|m| m.id == id))
            .or_else(|| {
                [last, moderator, Some("lead"), Some("pm")]
                    .into_iter()
                    .flatten()
                    .find_map(|id| online().find(|m| m.id == id))
            })
            .or_else(|| {
                online()
                    .min_by_key(|m| roster.iter().position(|id| id == &m.id).unwrap_or(usize::MAX))
            });
        match member {
            Some(m) => format!("发给 {}（输入 @ 切换对象或 @全员）", format::member_name(m)),
            None => "输入消息…（输入 @ 指定成员或 @全员）".into(),
        }
    }

    fn prepare_chat_scroll(&mut self, latest: Option<String>) {
        if self.chat_anchor_rowid.is_some() {
            // An anchored page starts at the first unread; it is never the live
            // tail, even when the page happens to fit the viewport. Revealing it
            // scrolls to the top once and keeps unread until the user returns
            // to the newest page later.
            self.chat_at_tail = false;
            self.pending_chat_bottom = false;
            if std::mem::take(&mut self.chat_anchor_scroll_pending) {
                self.chat_scroll.set_offset(gpui::point(px(0.), px(0.)));
            }
            self.rendered_chat_tail = latest;
            return;
        }
        let feed_changed = std::mem::take(&mut self.chat_feed_dirty);
        let gap = self.chat_scroll.max_offset().y + self.chat_scroll.offset().y;
        let pinned = self.pending_chat_bottom
            || gap <= px(0.)
            || (latest.is_some() && latest != self.rendered_chat_tail && gap <= px(24.));
        // Reading only advances when the transcript is parked at its tail; a
        // user who scrolled back into history keeps earlier messages unread.
        self.chat_at_tail = pinned;
        // A cached transcript never consumes the handle's scroll-to-bottom flag,
        // so only arm it on frames that actually re-render the feed.
        if pinned && feed_changed {
            self.pending_chat_bottom = false;
            self.chat_scroll.scroll_to_bottom();
        }
        self.rendered_chat_tail = latest;
    }

    /// Current send destination shown inside the composer: team · channel.
    pub(super) fn chat_destination_label(&self, cx: &Context<Self>) -> String {
        let language = crate::gpui_shell::config::ui_language(cx);
        let team = self
            .data
            .project
            .as_ref()
            .map(|project| {
                if project.name.is_empty() { project.id.clone() } else { project.name.clone() }
            })
            .unwrap_or_default();
        let thread_id = self.active_thread_id();
        let protocol = self.protocol_for_thread(&thread_id);
        let thread = self
            .data
            .threads
            .iter()
            .find(|thread| thread.id == thread_id)
            .cloned()
            .unwrap_or_else(|| crate::teams::ThreadInfo { id: thread_id, ..Default::default() });
        let channel = thread_display_title(language, &thread, protocol);
        format!("{team} · {channel}")
    }

    pub(super) fn render_group_chat_view(
        &mut self,
        cx: &mut Context<'_, Self>,
    ) -> gpui::AnyElement {
        // Polling and thread changes can alter available targets without editing the draft.
        self.chat_draft = self.draft_state(cx);
        let content = if self.wide_chat {
            h_flex()
                .size_full()
                .gap_3()
                .items_start()
                .debug_selector(|| "teams-chat-wide".into())
                .child(
                    div()
                        .w(gpui::relative(0.3))
                        .max_w(px(300.))
                        .h_full()
                        .child(self.render_discussions(cx)),
                )
                .child(div().flex_1().min_w_0().h_full().child(self.render_conversation(cx)))
                .into_any_element()
        } else if self.in_conversation {
            self.render_conversation(cx)
        } else {
            self.render_discussions(cx)
        };
        div()
            .flex_1()
            .min_h_0()
            .size_full()
            .debug_selector(|| "teams-view-messages".into())
            .when(self.follow_deferred && !self.matches.is_empty(), |view| {
                view.child(self.render_follow_deferred_banner(cx))
            })
            .child(content)
            .into_any_element()
    }

    /// Shown while an unsent draft holds the current team instead of following
    /// the terminal's project. Lists the projects that can be switched to.
    fn render_follow_deferred_banner(&self, cx: &mut Context<'_, Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let current = self.data.project.as_ref().map(|project| project.id.clone());
        let mut row = h_flex()
            .w_full()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .mb_1()
            .rounded_md()
            .bg(theme.warning.opacity(0.12))
            .debug_selector(|| "teams-follow-deferred".to_owned())
            .child(
                div()
                    .text_xs()
                    .text_color(theme.foreground)
                    .child("有未发送草稿，已暂缓跟随终端项目"),
            );
        for matched in &self.matches {
            if current.as_deref() == Some(matched.project_id.as_str()) {
                continue;
            }
            let id = matched.project_id.clone();
            let name = if matched.name.is_empty() { id.clone() } else { matched.name.clone() };
            let selector = format!("teams-follow-switch-{id}");
            row = row.child(
                Button::new(SharedString::from(selector.clone()))
                    .xsmall()
                    .ghost()
                    .label(format!("切换到 {name}"))
                    .debug_selector(move || selector.clone())
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.switch_project(id.clone(), cx);
                    })),
            );
        }
        row.into_any_element()
    }

    fn render_discussions(&self, cx: &mut Context<'_, Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let mut list = v_flex().w_full().gap_2().pr_2();
        for thread in self.available_threads() {
            let tid = thread.id.clone();
            let protocol = self.protocol_for_thread(&tid);
            let title = thread_display_title(language, &thread, protocol);
            let badge = protocol.map(|p| format::protocol_short_badge(language, p).0);
            let preview = thread
                .last_message_preview
                .clone()
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    self.messages(&tid)
                        .rev()
                        .find(|m| !format::is_noise_message(m, language))
                        .map(|m| {
                            format!(
                                "{} · {}",
                                participant_label(language, &self.data.members, &m.from_id),
                                sanitize_message_body(&m.body, language)
                                    .lines()
                                    .next()
                                    .unwrap_or_default()
                                    .chars()
                                    .take(70)
                                    .collect::<String>()
                            )
                        })
                        .or_else(|| {
                            thread
                                .last_activity_at
                                .as_deref()
                                .or(thread.updated_at.as_deref())
                                .map(short_time)
                                .map(str::to_owned)
                        })
                })
                .unwrap_or_else(|| language.text(Message::WorkspaceTeamsChatEmptyStream).into());
            let selector = format!("teams-chat-thread-{tid}");
            let selected = tid == self.selected_thread_id;
            let menu_id = tid.clone();
            list = list.child(
                div()
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |panel, event: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            panel.open_group_menu(menu_id.clone(), event.position, window, cx);
                        }),
                    )
                    .child(
                        selectors::selectable_chip(selector.clone(), selected)
                            .w_full()
                            .h(px(58.))
                            .overflow_hidden()
                            .debug_selector(move || selector.clone())
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .child(div().flex_1().truncate().child(title))
                                            .when(thread.unread_count > 0, |row| {
                                                row.child(
                                                    div()
                                                        .rounded_full()
                                                        .px_1()
                                                        .text_xs()
                                                        .bg(cx.theme().danger)
                                                        .text_color(cx.theme().primary_foreground)
                                                        .child(thread.unread_count.to_string()),
                                                )
                                            })
                                            .when_some(badge, |row, b| {
                                                row.child(div().text_xs().child(b))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .truncate()
                                            .child(single_line_preview(&preview)),
                                    ),
                            )
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.select_thread(tid.clone(), cx)
                            })),
                    ),
            );
        }
        let disabled = !self.online
            || self.data.daemon_offline
            || self.data.project.is_none()
            || self.creating_thread;
        v_flex()
            .size_full()
            .gap_2()
            .debug_selector(|| "teams-chat-threads".into())
            .child(
                Button::new("teams-chat-new-thread")
                    .small()
                    .icon(IconName::Plus)
                    .label(language.text(Message::WorkspaceTeamsChatNewThread))
                    .debug_selector(|| "teams-chat-new-thread".into())
                    .disabled(disabled)
                    .on_click(
                        cx.listener(|panel, _, window, cx| {
                            panel.open_new_thread_dialog(window, cx)
                        }),
                    ),
            )
            .child(div().flex_1().min_h_0().overflow_y_scrollbar().child(list))
            .into_any_element()
    }

    pub(super) fn processing_label(&self) -> Option<String> {
        let thread = self.active_thread_id();
        let mut busy = vec![];
        let mut working = vec![];
        for member in self.chat_targets().filter(|m| m.state == "running" && !m.on_leave) {
            let latest = self.messages(&thread).rev().find_map(|m| {
                if m.to_id == member.id {
                    return Some(m.status.clone());
                }
                if m.to_id != "all" {
                    return None;
                }
                let receipts: serde_json::Value =
                    serde_json::from_str(m.receipts_json.as_deref()?).ok()?;
                receipts.get(&member.id)?.as_str().map(str::to_owned)
            });
            if latest.as_deref() == Some("queued") {
                busy.push(member.id.as_str());
            } else {
                working.push(member.id.as_str());
            }
        }
        let mut labels = vec![];
        if !busy.is_empty() {
            labels.push(format!("【{}】忙碌中（新消息已排队，空闲后自动送达）", busy.join("、")));
        }
        if !working.is_empty() {
            labels.push(format!("【{}】正在处理中...", working.join("、")));
        }
        (!labels.is_empty()).then(|| labels.join(" · "))
    }

    fn render_conversation(&mut self, cx: &mut Context<'_, Self>) -> gpui::AnyElement {
        self.sync_chat_feed(cx);
        let feed = self.chat_feed.clone().expect("chat feed initialized above");
        let latest = feed.read(cx).model().latest();
        let rendered_tail = feed.read(cx).model().tail();
        // The feed owns the scroll container, so its cached layout has a definite
        // viewport size instead of needing content measurement.
        let feed_element =
            feed.cached(gpui::StyleRefinement::default().flex_1().min_h_0().w_full());
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let theme_secondary = theme.secondary;
        let theme_muted = theme.muted_foreground;
        let active_id = self.active_thread_id();
        let active_protocol = self.protocol_for_thread(&active_id).cloned();
        let title = self
            .data
            .threads
            .iter()
            .find(|t| t.id == active_id)
            .map(|t| thread_display_title(language, t, active_protocol.as_ref()))
            .unwrap_or_default();
        let manage_id = active_id.clone();
        let member_attention = self.chat_member_attention_count();
        let task_attention = self.chat_task_attention_count();
        let bar = h_flex()
            .gap_1()
            .items_center()
            .when(!self.wide_chat, |bar| {
                bar.child(
                    Button::new("chat-back")
                        .small()
                        .ghost()
                        .label(language.text(Message::WorkspaceTeamsChatBack))
                        .debug_selector(|| "teams-chat-back".into())
                        .on_click(cx.listener(|panel, _, _, cx| {
                            panel.in_conversation = false;
                            cx.notify();
                        })),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(title),
            )
            .child(
                Button::new("chat-detail-members")
                    .small()
                    .ghost()
                    .label(if member_attention > 0 {
                        format!("成员 {member_attention}")
                    } else {
                        "成员".to_owned()
                    })
                    .debug_selector(|| "teams-chat-members".into())
                    .on_click(cx.listener(|panel, _, window, cx| {
                        panel.open_chat_detail(
                            chat_details::ChatDetailView::Members,
                            window,
                            cx,
                        );
                    })),
            )
            .child(
                Button::new("chat-detail-tasks")
                    .small()
                    .ghost()
                    .label(if task_attention > 0 {
                        format!("任务 {task_attention}")
                    } else {
                        "任务".to_owned()
                    })
                    .debug_selector(|| "teams-chat-tasks".into())
                    .on_click(cx.listener(|panel, _, window, cx| {
                        panel.open_chat_detail(chat_details::ChatDetailView::Tasks, window, cx);
                    })),
            )
            .child(
                Button::new("chat-manage")
                    .small()
                    .ghost()
                    .label(language.text(Message::WorkspaceTeamsChatThreadMembers))
                    .debug_selector(|| "teams-chat-manage".into())
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        panel.open_group_dialog(manage_id.clone(), false, window, cx);
                    })),
            )
            .when(!self.wide_chat, |bar| {
                bar.child(
                    Button::new("chat-open")
                        .small()
                        .ghost()
                        .label(language.text(Message::WorkspaceTeamsChatOpenTab))
                        .debug_selector(|| "teams-chat-open-tab".into())
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(OpenChatTabRequested))),
                )
            });
        let status_bar = active_protocol.as_ref().map(|proto| {
            let status_dot = if proto.state == "aborted" {
                theme.muted_foreground
            } else if proto.is_terminal() {
                theme.success
            } else if proto.paused {
                theme.warning
            } else {
                theme.primary
            };
            let status_text =
                format::protocol_progress_line(language, Some(proto), &self.data.members);
            h_flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme.secondary)
                .debug_selector(|| "teams-chat-protocol-status".to_owned())
                .child(div().flex_shrink_0().w(px(7.0)).h(px(7.0)).rounded_full().bg(status_dot))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(theme.foreground)
                        .child(status_text),
                )
        });

        self.prepare_chat_scroll(latest.clone());
        let stream = v_flex().relative().flex_1().min_h_0().w_full().child(feed_element).when(
            self.feedback
                .as_ref()
                .is_some_and(|f| matches!(f.notice, Some(Message::WorkspaceTeamsChatSent))),
            |layer| {
                layer.child(
                    div()
                        .absolute()
                        .bottom_2()
                        .right_3()
                        .rounded_md()
                        .bg(theme_secondary)
                        .px_2()
                        .py_1()
                        .text_xs()
                        .debug_selector(|| "teams-chat-toast".into())
                        .child("✓ 已发送"),
                )
            },
        );

        let element = v_flex()
            .size_full()
            .min_h_0()
            .gap_2()
            .debug_selector(|| "teams-view-messages".to_owned())
            .child(bar)
            .when_some(
                self.data
                    .project
                    .as_ref()
                    .and_then(|p| self.pending_approvals(p).into_iter().next()),
                |column, approval| column.child(self.approval_banner(&approval, cx)),
            )
            .children(status_bar)
            .child(stream)
            .when_some(self.processing_label(), |view, label| {
                view.child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .truncate()
                        .text_xs()
                        .text_color(theme_muted)
                        .debug_selector(|| "teams-chat-processing".to_owned())
                        .child(label),
                )
            })
            .child(self.render_group_chat_composer(active_protocol.as_ref(), cx))
            .into_any_element();
        self.maybe_advance_thread_read(rendered_tail, cx);
        element
    }

    fn render_group_chat_composer(
        &self,
        active_protocol: Option<&ThreadProtocol>,
        cx: &mut Context<'_, Self>,
    ) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let candidates = self.chat_draft.candidates.clone();
        let sending = self.chat_sending;
        let offline = self.data.daemon_offline || self.data.approval_config.daemon_offline;
        let can_send = self.data.project.is_some()
            && !sending
            && !offline
            && (self.chat_draft.has_text || !self.chat_files.is_empty())
            && self.online;
        let can_decide_protocol = active_protocol
            .filter(|proto| !proto.is_terminal() && proto.terminals.iter().any(|s| s != "aborted"))
            .cloned();

        let mut composer = v_flex()
            .gap_1()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            // submit_on_enter emits PressEnter and bubbles the action. Consume it
            // here so the host cannot also insert a newline into a mention or draft.
            .on_action(|_: &gpui_component::input::Enter, _, cx| cx.stop_propagation())
            .capture_action(cx.listener(|panel, _: &gpui_component::input::Paste, _, cx| panel.paste_chat_files(cx)))
            .debug_selector(|| "teams-chat-composer".to_owned())
            .flex_shrink_0()
            .child(
                div()
                    .w_full()
                    .truncate()
                    .text_xs()
                    .text_color(muted)
                    .debug_selector(|| "teams-chat-destination".to_owned())
                    .child(self.chat_destination_label(cx)),
            )
            .child(
                h_flex().id("teams-chat-resize").w_full().h(px(10.)).justify_center()
                    .debug_selector(|| "teams-chat-resize".into())
                    .cursor_row_resize().rounded_md()
                    .hover(|s| s.bg(theme.secondary))
                    .active(|s| s.bg(theme.primary.opacity(0.15)))
                    .child(div().w(px(36.)).h(px(3.)).rounded_full().bg(theme.border))
                    .on_drag(ResizeComposer(Default::default()), |_, _, _, cx| {
                        cx.new(|_| ResizeComposer(Default::default()))
                    })
                    .on_drag_move::<ResizeComposer>(cx.listener(|panel, event: &gpui::DragMoveEvent<ResizeComposer>, _, cx| {
                        // Keep the initial anchor even when multiple events arrive before layout.
                        let anchor = &event.drag(cx).0;
                        let bottom = anchor.get().unwrap_or_else(|| {
                            let bottom = panel.chat_height + f32::from(event.bounds.center().y);
                            anchor.set(Some(bottom));
                            bottom
                        });
                        panel.chat_height = (bottom - f32::from(event.event.position.y)).clamp(56., 280.);
                        cx.notify();
                    })),
            )
            .when(self.reply.is_some(), |column| column.capture_action(cx.listener(|panel, _: &gpui_component::input::Escape, _, cx| {
                panel.reply = None;
                cx.stop_propagation();
                cx.notify();
            })))
            .when(!candidates.is_empty(), |column| {
                let len = candidates.len();
                column.capture_action(cx.listener(move |panel, _: &gpui_component::input::MoveUp, _, cx| {
                    panel.mention_index = (panel.mention_index + len - 1) % len;
                    cx.stop_propagation();
                    cx.notify();
                })).capture_action(cx.listener(move |panel, _: &gpui_component::input::MoveDown, _, cx| {
                    panel.mention_index = (panel.mention_index + 1) % len;
                    cx.stop_propagation();
                    cx.notify();
                }))
            })
            .when_some(self.reply.as_ref(), |column, (_, line)| column.child(h_flex()
                .child(div().flex_1().min_w_0().truncate().text_xs().text_color(muted).child(line.clone()))
                .child(Button::new("cancel-reply").small().ghost().label("×").on_click(cx.listener(|panel, _, _, cx| {
                    panel.reply = None;
                    cx.notify();
                })))));
        if !self.chat_files.is_empty() {
            composer = composer.child(self.file_chips(&self.chat_files, "draft", true, cx));
        }
        for member in self.chat_targets().filter(|m| self.chat_draft.mentioned.contains(&m.id)) {
            composer = composer.child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .text_xs()
                    .text_color(muted)
                    .child(member_identity::avatar(&member.id, 16.0))
                    .child(format!("@{}", format::member_name(member))),
            );
        }
        if !candidates.is_empty() {
            let mut list = v_flex().p_1().bg(theme.secondary).rounded_md();
            for (index, id) in candidates.into_iter().enumerate() {
                let selector = format!("teams-mention-{id}");
                let avatar_selector = format!("teams-mention-avatar-{id}");
                let display = self
                    .data
                    .members
                    .iter()
                    .find(|m| m.id == id)
                    .map(format::member_name)
                    .unwrap_or_else(|| id.clone());
                let recipient = id.clone();
                list = list.child(
                    selectors::selectable_chip(
                        SharedString::from(selector.clone()),
                        index == self.mention_index,
                    )
                    .debug_selector(move || selector.clone())
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                member_identity::avatar(&id, 18.0)
                                    .debug_selector(move || avatar_selector.clone()),
                            )
                            .child(div().truncate().child(format!("@{display}"))),
                    )
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        panel.insert_mention(&recipient, window, cx)
                    })),
                );
            }
            // Keep positioning and hit testing on the scroll container itself.
            composer = composer.relative().child(gpui::deferred(
                div()
                    .id("teams-mention-list")
                    .absolute()
                    .bottom(gpui::relative(1.))
                    .left_0()
                    .w_full()
                    .max_h(px(160.))
                    .overflow_y_scroll()
                    .occlude()
                    .child(list),
            ));
        }

        if let Some(input) = &self.chat_input {
            let mut action_row = h_flex()
                .child(
                    Button::new("teams-add-file")
                        .small()
                        .ghost()
                        .label("＋")
                        .tooltip("添加图片或文件")
                        .on_click(cx.listener(|panel, _, _, cx| panel.pick_chat_files(cx))),
                )
                .items_center()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .debug_selector(|| "teams-chat-input".to_owned())
                        .child(
                            Input::new(input)
                                .h(px(self.chat_height))
                                .w_full()
                                .accessibility_id("teams-chat-message"),
                        ),
                )
                .child(
                    Button::new("teams-chat-send")
                        .small()
                        .debug_selector(|| "teams-chat-send".to_owned())
                        .label(language.text(if sending {
                            Message::WorkspaceTeamsChatSending
                        } else {
                            Message::WorkspaceTeamsChatSend
                        }))
                        .disabled(!can_send)
                        .on_click(cx.listener(|panel, _, window, cx| {
                            panel.send_chat(window, cx);
                        })),
                );
            if let Some(proto) = can_decide_protocol {
                let decide_disabled = self.overriding_thread || !self.online || offline;
                action_row = action_row.child(
                    Button::new("teams-chat-decide")
                        .small()
                        .primary()
                        .debug_selector(|| "teams-chat-decide".to_owned())
                        .label(language.text(Message::WorkspaceTeamsChatDecide))
                        .disabled(decide_disabled)
                        .on_click(cx.listener(move |panel, _, window, cx| {
                            panel.open_decide_dialog(proto.clone(), window, cx);
                        })),
                );
            }
            composer = composer.child(action_row);
        }
        composer.into_any_element()
    }
}

#[test]
fn reply_preview_and_multiple_mentions_use_utf8_boundaries() {
    assert_eq!(quote("甲", " 一\r\n 二\t三 "), "↩ 回复 甲：一 二 三");
    assert_eq!(quote("乙", &"好".repeat(41)), format!("↩ 回复 乙：{}…", "好".repeat(40)));
    let text = "请 @dev @pm 处理";
    assert_eq!(mention_prefix(text, "请 @dev @p".len()), Some("p"));
    assert_eq!(mention_prefix(text, text.len()), None);
    assert_eq!(mention_prefix("a@b", 3), None);
}

fn thread_sort_rank(thread: &ThreadInfo, protocol: Option<&ThreadProtocol>) -> u8 {
    if thread.id == "general" {
        0
    } else if let Some(proto) = protocol {
        if proto.is_terminal() { 3 } else { 1 }
    } else {
        2
    }
}

pub(super) fn thread_display_title(
    language: UiLanguage,
    thread: &ThreadInfo,
    protocol: Option<&ThreadProtocol>,
) -> String {
    if thread.id == "general" {
        return language.text(Message::WorkspaceTeamsChatGeneralThread).to_owned();
    }
    let title = Some(thread.title.trim())
        .filter(|text| !text.is_empty() && *text != thread.id)
        .or_else(|| protocol.and_then(|proto| proto.title.as_deref()).map(str::trim))
        .unwrap_or_default();
    if !title.is_empty() && title != thread.id {
        return title.to_owned();
    }
    thread.id.clone()
}
