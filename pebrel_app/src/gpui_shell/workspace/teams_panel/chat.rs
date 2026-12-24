//! Shared discussion directory, conversation and composer for both Teams surfaces.

use super::*;

#[path = "chat_collab.rs"]
mod chat_collab;

use crate::i18n::UiLanguage;
use crate::teams::{ThreadInfo, ThreadProtocol};

const CHAT_STREAM_LIMIT: usize = 50;
/// Scrolling farther than this from the newest message reveals the jump button.
const CHAT_JUMP_THRESHOLD_PX: f32 = 140.0;

/// Count messages newer than the previously rendered tail. A missing baseline
/// yields zero so initial loads never look like incoming messages.
fn count_messages_after_tail(
    messages: &[TeamMessage],
    previous_tail: Option<&str>,
) -> u32 {
    let Some(previous) = previous_tail else { return 0 };
    match messages.iter().position(|message| message.id == previous) {
        Some(index) => messages.len().saturating_sub(index + 1).min(u32::MAX as usize) as u32,
        None => messages.len().min(u32::MAX as usize) as u32,
    }
}

/// Count per-channel live messages newer than the last accounted tail. A
/// missing baseline or a tail dropped from the bounded channel page counts
/// every visible message as new.
fn count_live_messages_after(live_ids: &[String], previous_tail: Option<&str>) -> u32 {
    let Some(previous) = previous_tail else { return live_ids.len().min(u32::MAX as usize) as u32 };
    match live_ids.iter().position(|id| id == previous) {
        Some(index) => live_ids.len().saturating_sub(index + 1).min(u32::MAX as usize) as u32,
        None => live_ids.len().min(u32::MAX as usize) as u32,
    }
}

/// Displayable message ids for one channel from its newest per-channel page.
fn live_channel_message_ids(
    messages: &[TeamMessage],
    channel: &str,
    language: UiLanguage,
) -> Vec<String> {
    messages
        .iter()
        .filter(|m| m.thread_id == channel || (channel == "general" && m.thread_id.is_empty()))
        .filter(|m| !format::is_noise_message(m, language))
        .map(|m| m.id.clone())
        .collect()
}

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

#[derive(Clone, Default, PartialEq)]
pub(super) struct DraftState {
    pub(super) has_text: bool,
    /// Picker rows in display order; empty while the picker is closed or the
    /// current term matches nobody.
    pub(super) candidates: Vec<chat_mentions::MentionCandidate>,
    pub(super) mentioned: Vec<String>,
    /// The caret is editing an `@term` token and the user has not closed this
    /// exact token with Esc. Zero matches still count as open so Enter/Tab are
    /// consumed instead of sending a half-typed mention.
    pub(super) picker_open: bool,
}

impl TeamsPanel {
    pub(super) fn reset_chat_input(&mut self) {
        self.chat_input = None;
        self.chat_draft = DraftState::default();
        self.mention_index = 0;
        self.mention_dismissed = None;
        self.draft_joint_override = None;
    }

    pub(super) fn reload_multi_mention_default(&mut self) {
        self.multi_mention_default = (self.load_multi_mention_default_fn)();
        self.draft_joint_override = None;
    }

    pub(super) fn choose_joint_mode(&mut self, mode: MultiMentionDefault, cx: &mut Context<Self>) {
        if self.draft_joint_override != Some(mode) {
            self.draft_joint_override = Some(mode);
            cx.notify();
        }
    }

    /// Whether the active conversation may broadcast to everyone: the team
    /// channel always can, protocol groups only when they address more than
    /// one participant.
    fn allows_all_mention(&self, targets: &[Member]) -> bool {
        !targets.is_empty() && (self.active_thread_id() == "general" || targets.len() > 1)
    }

    pub(super) fn draft_state(&self, cx: &Context<Self>) -> DraftState {
        let Some(input) = &self.chat_input else { return DraftState::default() };
        let state = input.read(cx);
        let text = state.value();
        let targets: Vec<Member> = self.chat_targets().cloned().collect();
        let allow_all = self.allows_all_mention(&targets);
        let mut draft = DraftState {
            has_text: !text.trim().is_empty(),
            mentioned: chat_mentions::mention_tokens(text.trim_end(), &targets, allow_all),
            ..Default::default()
        };
        if let Some(query) = chat_mentions::mention_query(&text, state.cursor()) {
            draft.picker_open = self.mention_dismissed.as_ref() != Some(&query.dismiss_key());
            if draft.picker_open {
                draft.candidates =
                    chat_mentions::mention_candidates(&targets, allow_all, &query.term);
            }
        }
        draft
    }

    /// Recomputes the draft/mention state from the input and stores it.
    pub(super) fn refresh_chat_draft(&mut self, cx: &Context<Self>) -> DraftState {
        let next = self.draft_state(cx);
        self.chat_draft = next.clone();
        next
    }

    /// Current `@term` token identity, used to remember an Esc dismissal.
    fn mention_dismiss_key(&self, cx: &Context<Self>) -> Option<(usize, String)> {
        let input = self.chat_input.as_ref()?;
        let state = input.read(cx);
        chat_mentions::mention_query(&state.value(), state.cursor()).map(|query| query.dismiss_key())
    }

    /// Closes the picker for the token under the caret without touching the
    /// draft. Returns whether a picker was open.
    pub(super) fn dismiss_mention_picker(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.draft_state(cx).picker_open {
            return false;
        }
        self.mention_dismissed = self.mention_dismiss_key(cx);
        self.refresh_chat_draft(cx);
        true
    }

    /// Confirms the highlighted candidate (if any) and returns whether the
    /// picker consumed the key. Zero matches still consume Enter/Tab.
    pub(super) fn accept_mention_candidate(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let draft = self.refresh_chat_draft(cx);
        if !draft.picker_open {
            return false;
        }
        let candidate = draft.candidates.get(self.mention_index).cloned();
        if let Some(candidate) = candidate {
            self.insert_mention(&candidate.id, window, cx);
        } else {
            cx.notify();
        }
        true
    }

    pub(super) fn insert_mention(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = &self.chat_input else { return };
        input.update(cx, |state, cx| {
            let text = state.value();
            let cursor = state.cursor();
            if let Some(query) = chat_mentions::mention_query(&text, cursor) {
                state.set_selected_range(query.start..query.end, cx);
                state.replace(format!("@{id} "), window, cx);
                state.focus(window, cx);
            }
        });
        self.mention_index = 0;
        self.mention_dismissed = None;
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
        let revocable = chat_undo::can_revoke(&message);
        let restorable = chat_undo::can_restore(&message);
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
            if revocable {
                let owner = owner.clone();
                let target = message.clone();
                menu = menu.item(
                    PopupMenuItem::element(|_, _| {
                        div().debug_selector(|| "teams-chat-revoke".into()).child("撤销")
                    })
                    .on_click(move |_, _, cx| {
                        if let Some(panel) = owner.upgrade() {
                            panel.update(cx, |panel, cx| {
                                panel.member_menu = None;
                                panel.revoke_chat_message(target.clone(), cx);
                            });
                        }
                    }),
                );
            }
            if restorable {
                let owner = owner.clone();
                let target = message.clone();
                menu = menu.item(
                    PopupMenuItem::element(|_, _| {
                        div().debug_selector(|| "teams-chat-restore".into()).child("继续编辑")
                    })
                    .on_click(move |_, window, cx| {
                        if let Some(panel) = owner.upgrade() {
                            panel.update(cx, |panel, cx| {
                                panel.member_menu = None;
                                panel.restore_revoked_draft(target.clone(), window, cx);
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
        if self.conversation_visible() {
            if !self.chat_detail.is_open() {
                self.show_chat_detail(chat_details::ChatDetailView::Members, cx);
            }
            self.open_chat_member(member.id.clone(), window, cx);
        } else {
            self.open_sidebar_member_detail(member.id.clone(), window, cx);
        }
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
        let edit_owner = owner.clone();
        let edit_id = member.id.clone();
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
                PopupMenuItem::element(move |_, _| {
                    div().debug_selector(|| "teams-member-agent-editor".into())
                        .child(language.text(Message::WorkspaceTeamsWorkspaceEditAgent))
                })
                .on_click({
                    let owner = edit_owner.clone();
                    let id = edit_id.clone();
                    move |_, window, cx| {
                        if let Some(panel) = owner.upgrade() {
                            panel.update(cx, |panel, cx| {
                                panel.member_menu = None;
                                panel.open_member_agent_editor(&id, window, cx);
                            });
                        }
                    }
                }),
            )
            .item(
                PopupMenuItem::element(move |_, _| {
                    div()
                        .debug_selector(|| "teams-member-output".into())
                        .child(language.text(Message::WorkspaceTeamsWorkspaceMemberDetails))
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
        if self.data.discussion_list_failed || self.data.threads.is_empty()
            || self.data.threads.iter().any(|thread| thread.id == current) {
            current.to_owned()
        } else {
            "general".to_owned()
        }
    }

    pub(super) fn available_threads(&self) -> Vec<&ThreadInfo> {
        self.sorted_discussions(&self.data.threads, true)
    }

    fn sorted_discussions<'a>(&self, threads: &'a [ThreadInfo], bound: bool) -> Vec<&'a ThreadInfo> {
        let mut list: Vec<_> = threads.iter().collect();
        let rank = |thread: &ThreadInfo| {
            let protocol = bound.then(|| self.protocol_for_thread(&thread.id)).flatten();
            thread_sort_rank(thread, protocol)
        };
        list.sort_by(|left, right| {
            let left_rank = rank(left);
            let right_rank = rank(right);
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
        self.discussion_sidebar.new_discussion_project = None;
        if self.select_channel(thread_id, cx) {
            self.sync_chat_feed(cx);
            self.start_fetch(cx);
        }
        cx.notify();
    }

    /// Update the channel and its saved view before the caller chooses what to fetch.
    pub(super) fn select_channel(&mut self, thread_id: String, cx: &mut Context<'_, Self>) -> bool {
        let was_anchored = self.chat_anchor_rowid.is_some();
        self.chat_unseen_count = 0;
        self.chat_jump_visible = false;
        self.chat_anchor_live = None;
        if self.selected_thread_id != thread_id {
            self.stash_channel_view(cx);
        }
        self.in_conversation = true;
        self.pending_chat_bottom = true;
        self.chat_read_tail = None;
        self.chat_read_inflight = None;
        self.chat_read_retry_pending = false;
        self.chat_anchor_rowid = None;
        self.chat_anchor_scroll_pending = false;
        self.pending_anchor_refetch = false;
        self.pending_reminder_jump = None;
        if self.selected_thread_id == thread_id {
            // Re-selecting an anchored channel returns to the newest messages.
            return was_anchored;
        }
        self.stash_current_draft(cx);
        self.selected_thread_id = thread_id;
        self.load_current_draft();
        self.sync_draft_refs(cx);
        self.restore_channel_view(cx);
        self.remember_channel();
        true
    }

    /// Rebuilds the cached transcript from current snapshot state. Returns
    /// whether the feed changed; callers outside a draw get a notified feed.
    pub(super) fn sync_chat_feed(&mut self, cx: &mut Context<'_, Self>) -> bool {
        self.sync_chat_feed_inner(None, cx)
    }

    fn sync_chat_feed_inner(
        &mut self,
        show_model_badge: Option<bool>,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let language = crate::gpui_shell::config::ui_language(cx);
        let feed = self.ensure_chat_feed(cx);
        let effective_show_model =
            show_model_badge.unwrap_or_else(|| feed.read(cx).model().show_model_badge);
        let model = self.chat_feed_model(language, effective_show_model);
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

    /// Jump the chat transcript to the original message of a reply quote.
    /// Missing targets (outside the loaded window) are a safe no-op.
    pub(super) fn jump_to_reply_target(&mut self, target_id: &str, cx: &mut Context<Self>) {
        let Some(feed) = &self.chat_feed else { return };
        let Some(index) = feed
            .read(cx)
            .model()
            .messages
            .iter()
            .position(|message| message.id == target_id)
        else {
            return;
        };
        self.chat_feed_dirty = false;
        self.chat_at_tail = false;
        self.pending_chat_bottom = false;
        self.chat_scroll.scroll_to_top_of_item(index);
        cx.notify();
    }

    pub(super) fn toggle_message_fold(
        &mut self,
        project_id: Option<String>,
        thread_id: String,
        message_id: String,
        expanded: bool,
        cx: &mut Context<'_, Self>,
    ) {
        let project = project_id
            .or_else(|| self.data.project.as_ref().map(|project| project.id.clone()))
            .unwrap_or_default();
        self.chat_folds.set_override(&project, &thread_id, &message_id, expanded);
        self.sync_chat_feed(cx);
        cx.notify();
    }

    fn chat_feed_model(
        &self,
        language: crate::i18n::UiLanguage,
        show_model_badge: bool,
    ) -> super::chat_feed::ChatFeedModel {
        let id = self.active_thread_id();
        let project_id = self.data.project.as_ref().map(|project| project.id.clone());
        let fold_overrides = self
            .chat_folds
            .channel_overrides(project_id.as_deref().unwrap_or_default(), &id);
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
                    super::chat_feed::ReplyPreview {
                        author_id: source.from_id.clone(),
                        text: quote(
                            &participant_label(language, &self.data.members, &source.from_id),
                            &source.body,
                        ),
                    },
                );
            }
        }
        super::chat_feed::ChatFeedModel {
            project_id,
            project_root: self.data.project.as_ref().map(|project| PathBuf::from(&project.root)),
            project_wsl_distro: self.data.project.as_ref().and_then(|project| {
                wsl_distro_for(project.runtime.as_deref(), project.wsl_distro.as_deref())
                    .map(str::to_owned)
            }),
            thread_id: id,
            members: self.data.members.clone(),
            messages,
            replies,
            card_entries: self.card_ui.entries.clone(),
            card_inputs: self.card_ui.inputs.clone(),
            joint_reviews: self.data.joint_reviews.clone(),
            fold_overrides,
            show_model_badge,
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

    pub(super) fn messages<'a>(&'a self, id: &'a str) -> impl DoubleEndedIterator<Item = &'a TeamMessage> {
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

    fn prepare_chat_scroll(
        &mut self,
        latest: Option<String>,
        feed: &gpui::Entity<super::chat_feed::ChatFeed>,
        cx: &App,
    ) {
        let feed_model = feed.read(cx);
        let messages = &feed_model.model().messages;
        if let Some(anchor_id) = self.chat_folds.take_pending_anchor()
            && let Some(index) = messages.iter().position(|message| message.id == anchor_id)
        {
            self.chat_feed_dirty = false;
            self.pending_chat_bottom = false;
            self.chat_at_tail = false;
            self.chat_scroll.scroll_to_top_of_item(index);
            self.rendered_chat_tail = latest;
            return;
        }
        if self.chat_anchor_rowid.is_some() {
            // An anchored page starts at the first unread; it is never the live
            // tail, even when the page happens to fit the viewport. Revealing it
            // scrolls to the top once and keeps unread until the user returns
            // to the newest page later.
            self.chat_at_tail = false;
            self.pending_chat_bottom = false;
            self.chat_jump_visible = true;
            if let Some(live) = self.data.thread_live_messages.as_ref() {
                let live_ids = live_channel_message_ids(
                    live,
                    &self.active_thread_id(),
                    crate::gpui_shell::config::ui_language(cx),
                );
                let live_tail = live_ids.last().cloned();
                if self.chat_anchor_live.is_none() {
                    // Existing unread history at entry is the baseline, not new arrivals.
                    self.chat_anchor_live = Some(AnchorLiveBaseline { tail: live_tail });
                    self.chat_unseen_count = 0;
                } else {
                    let added = count_live_messages_after(
                        &live_ids,
                        self.chat_anchor_live
                            .as_ref()
                            .and_then(|baseline| baseline.tail.as_deref()),
                    );
                    if added > 0 {
                        self.chat_unseen_count = self.chat_unseen_count.saturating_add(added);
                    }
                    if let Some(tail) = live_tail
                        && let Some(baseline) = self.chat_anchor_live.as_mut()
                    {
                        baseline.tail = Some(tail);
                    }
                }
            }
            if std::mem::take(&mut self.chat_anchor_scroll_pending) {
                self.chat_scroll.set_offset(gpui::point(px(0.), px(0.)));
            }
            self.rendered_chat_tail = latest;
            return;
        }
        let feed_changed = std::mem::take(&mut self.chat_feed_dirty);
        let gap = self.chat_scroll.max_offset().y + self.chat_scroll.offset().y;
        let latest_changed = latest.is_some() && latest != self.rendered_chat_tail;
        let pinned = self.pending_chat_bottom
            || gap <= px(0.)
            || (latest_changed && gap <= px(24.));
        // Reading only advances when the transcript is parked at its tail; a
        // user who scrolled back into history keeps earlier messages unread.
        self.chat_at_tail = pinned;
        self.chat_jump_visible = !pinned && gap > px(CHAT_JUMP_THRESHOLD_PX);
        if pinned {
            self.chat_unseen_count = 0;
        } else if latest_changed {
            let added = count_messages_after_tail(messages, self.rendered_chat_tail.as_deref());
            self.chat_unseen_count = self.chat_unseen_count.saturating_add(added);
        }
        // A cached transcript never consumes the handle's scroll-to-bottom flag,
        // so only arm it on frames that actually re-render the feed.
        if pinned && feed_changed {
            self.pending_chat_bottom = false;
            self.chat_scroll.scroll_to_bottom();
        }
        self.rendered_chat_tail = latest;
    }

    /// Return the transcript to the newest page from an off-tail or anchored view.
    pub(super) fn jump_chat_to_bottom(&mut self, cx: &mut Context<Self>) {
        let was_anchored =
            self.chat_anchor_rowid.is_some() || self.pending_anchor_refetch;
        self.chat_anchor_rowid = None;
        self.chat_anchor_scroll_pending = false;
        self.pending_anchor_refetch = false;
        self.chat_anchor_live = None;
        self.pending_chat_bottom = true;
        self.chat_unseen_count = 0;
        self.chat_jump_visible = false;
        if was_anchored {
            self.start_fetch(cx);
        } else {
            self.chat_feed_dirty = true;
            if let Some(feed) = &self.chat_feed {
                feed.update(cx, |_, cx| cx.notify());
            }
        }
        cx.notify();
    }

    /// Current send destination shown inside the composer: team · channel.
    pub(super) fn render_group_chat_view(
        &mut self,
        composer_width: gpui::Pixels,
        cx: &mut Context<'_, Self>,
    ) -> gpui::AnyElement {
        // Polling and thread changes can alter available targets without editing the draft.
        self.chat_draft = self.draft_state(cx);
        let content = if self.wide_chat || self.in_conversation {
            self.render_conversation(composer_width, cx)
        } else {
            self.data.project.as_ref().map_or_else(
                || div().into_any_element(),
                |project| self.render_discussions(project, cx),
            )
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

    pub(super) fn render_discussions(
        &self,
        project: &ProjectSummary,
        cx: &mut Context<'_, Self>,
    ) -> gpui::AnyElement {
        use super::discussion_sidebar::{DiscussionList, discussion_daemon_available, sidebar_row};

        let language = crate::gpui_shell::config::ui_language(cx);
        let bound = self.data.project.as_ref().is_some_and(|active| active.id == project.id);
        let theme = cx.theme().clone();
        let font = theme.font_size;
        let muted = theme.muted_foreground;
        let mut list = v_flex().w_full().gap_1().text_size(font * (12. / 14.)).line_height(font * (16. / 14.));
        let threads = match self.discussion_list(project) {
            DiscussionList::Ready(threads) if threads.is_empty() => {
                list = list.child(language.text(Message::CommonNoResults));
                Vec::new()
            },
            DiscussionList::Ready(_) if bound && !self.data.threads.is_empty()
                && !self.data.discussion_list_failed => self.available_threads(),
            DiscussionList::Ready(threads) => self.sorted_discussions(threads, false),
            DiscussionList::Loading => {
                list = list.child(language.text(Message::CommonLoading));
                Vec::new()
            },
            DiscussionList::Unavailable => {
                list = list.child(language.text(Message::WorkspaceTeamsWorkspaceOffline));
                Vec::new()
            },
            DiscussionList::Failed => {
                let target = project.id.clone();
                let selector = format!("teams-retry-discussions-{target}");
                list = list.child(Button::new(SharedString::from(selector.clone()))
                    .small()
                    .debug_selector(move || selector.clone())
                    .label(language.text(Message::CommonRetry))
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        if panel.data.project.as_ref().is_some_and(|project| project.id == target) {
                            panel.start_fetch(cx);
                        } else {
                            panel.refresh_project_discussions(&target, cx);
                        }
                    })));
                Vec::new()
            },
        };
        for thread in threads {
            let tid = thread.id.clone();
            let protocol = bound.then(|| self.protocol_for_thread(&tid)).flatten();
            let title = thread_display_title(language, thread, protocol);
            let badge = protocol.map(|p| format::protocol_short_badge(language, p).0);
            let preview = thread
                .last_message_preview
                .clone()
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    bound.then(|| self.messages(&tid)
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
                        })).flatten()
                        .or_else(|| {
                            thread
                                .last_activity_at
                                .as_deref()
                                .or(thread.updated_at.as_deref())
                                .map(short_time)
                        })
                })
                .unwrap_or_else(|| language.text(Message::WorkspaceTeamsChatEmptyStream).into());
            let project_id = project.id.clone();
            let selector = if bound {
                format!("teams-chat-thread-{tid}")
            } else {
                format!("teams-chat-thread-{project_id}-{tid}")
            };
            let selected = bound && tid == self.selected_thread_id;
            let selected_selector = format!("{selector}-selected");
            let menu_id = tid.clone();
            list = list.child(
                div()
                    .when(bound, |row| row.on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |panel, event: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            panel.open_group_menu(menu_id.clone(), event.position, window, cx);
                        }),
                    ))
                    .child(
                        sidebar_row(&selector, selected, cx)
                            .w_full()
                            .h_auto()
                            .py_1()
                            .overflow_hidden()
                            .aria_label(title.clone())
                            .debug_selector(move || selector.clone())
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .child({
                                                let hash_selector = format!("teams-thread-hash-{tid}");
                                                div().flex_shrink_0().text_color(muted)
                                                    .debug_selector(move || hash_selector.clone())
                                                    .child("#")
                                            })
                                            .child(div().flex_1().min_w_0().truncate()
                                                .when(selected, |label| label.debug_selector(move || selected_selector.clone()))
                                                .child(title))
                                            .when(thread.unread_count > 0, |row| {
                                                row.child(
                                                    div()
                                                        .rounded_full()
                                                        .px_1()
                                                        .text_size(font * (12. / 14.))
                                                        .bg(cx.theme().danger)
                                                        .text_color(cx.theme().danger_foreground)
                                                        .child(thread.unread_count.to_string()),
                                                )
                                            })
                                            .when_some(badge, |row, b| {
                                                row.child(div().text_size(font * (12. / 14.)).child(b))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(font * (12. / 14.))
                                            .line_height(font * (16. / 14.))
                                            .font_weight(gpui::FontWeight::NORMAL)
                                            .text_color(muted)
                                            .truncate()
                                            .child(single_line_preview(&preview)),
                                    ),
                            )
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.open_project_discussion(project_id.clone(), tid.clone(), cx);
                            })),
                    ),
            );
        }
        let disabled = !self.online || self.creating_thread
            || if bound { self.data.daemon_offline } else { !discussion_daemon_available(project) };
        let project_id = project.id.clone();
        let new_selector = if bound {
            "teams-chat-new-thread".to_owned()
        } else {
            format!("teams-chat-new-thread-{project_id}")
        };
        v_flex()
            .w_full()
            .when(!self.wide_chat, |list| list.h_full())
            .gap_1()
            .debug_selector(|| "teams-chat-threads".into())
            .child(if self.wide_chat {
                list.into_any_element()
            } else {
                div().flex_1().min_h_0().overflow_y_scrollbar().child(list).into_any_element()
            })
            .child(
                Button::new(SharedString::from(new_selector.clone()))
                    .xsmall()
                    .ghost()
                    .icon(IconName::Plus)
                    .label(language.text(Message::WorkspaceTeamsChatNewThread))
                    .text_size(font * (12. / 14.))
                    .text_color(muted)
                    .debug_selector(move || new_selector.clone())
                    .disabled(disabled)
                    .on_click(
                        cx.listener(move |panel, _, window, cx| {
                            panel.open_project_new_discussion(project_id.clone(), window, cx);
                        }),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn collaborating_members(&self) -> Vec<(&Member, bool)> {
        let thread = self.active_thread_id();
        self.chat_targets()
            .filter(|member| member.state == "running" && !member.on_leave)
            .map(|member| {
                let latest = self.messages(&thread).rev().find_map(|message| {
                    if message.to_id == member.id {
                        return Some(message.status == "queued");
                    }
                    // Agent mentions may add receipts even on a direct message.
                    let receipts: serde_json::Value =
                        serde_json::from_str(message.receipts_json.as_deref()?).ok()?;
                    Some(receipts.get(&member.id)?.as_str()? == "queued")
                });
                (member, latest.unwrap_or(false))
            })
            .collect()
    }

    pub(super) fn protocol_capsule_background(status: gpui::Hsla) -> gpui::Hsla {
        status.opacity(0.14)
    }

    pub(super) fn channel_title_style(
        theme: &gpui_component::Theme,
    ) -> (gpui::Pixels, gpui::Pixels, gpui::FontWeight) {
        (theme.font_size, theme.font_size * (20. / 14.), gpui::FontWeight::SEMIBOLD)
    }

    /// Single top-right 「详情」 entry. It owns the stable trigger focus
    /// handle so every close path returns focus here instead of the composer.
    fn render_chat_detail_trigger(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let open = self.chat_detail.is_open();
        let focus = self.chat_detail.trigger_focus(cx);
        let label = language.text(Message::WorkspaceTeamsWorkspaceDetails);
        let tooltip = language.text(Message::WorkspaceTeamsWorkspaceDetailsLabel);
        let hover_bg = if cx.theme().mode.is_dark() {
            theme.secondary.lighten(0.1).opacity(0.8)
        } else {
            theme.secondary.darken(0.1).opacity(0.8)
        };
        let active_bg = theme.tokens.secondary_active;
        let fg = theme.secondary_foreground;
        let ring = theme.ring;
        h_flex()
            .id("chat-detail")
            .debug_selector(|| "teams-chat-details".into())
            .track_focus(&focus)
            .tab_index(0)
            .role(gpui::Role::Button)
            .aria_label(tooltip)
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(tooltip).build(window, cx)
            })
            .flex_shrink_0()
            .h(px(24.0))
            .px_2()
            .gap_1()
            .items_center()
            .justify_center()
            .rounded(theme.radius)
            .border_1()
            .border_color(gpui::transparent_black())
            .cursor_pointer()
            .text_color(fg)
            .text_size(px(13.0))
            .font_weight(gpui::FontWeight::MEDIUM)
            .when(open, move |button| button.bg(active_bg))
            .hover(move |button| button.bg(hover_bg))
            .focus(move |button| button.border_color(ring))
            .on_key_down(cx.listener(|panel, event, window, cx| {
                if selectors::is_activate_key(event, false) {
                    cx.stop_propagation();
                    panel.toggle_workspace_details(window, cx);
                }
            }))
            .on_click(cx.listener(|panel, _, window, cx| {
                panel.toggle_workspace_details(window, cx);
            }))
            .child(Icon::new(IconName::PanelRight).xsmall().flex_shrink_0())
            .child(div().flex_none().line_height(gpui::relative(1.0)).child(label))
            .into_any_element()
    }

    pub(super) fn render_conversation_header(
        &self,
        width: gpui::Pixels,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        use super::chat_workspace::{OVERLAY_WORKSPACE, STACKED_HEADER, team_list_width};
        use gpui_component::menu::PopupMenuItem;

        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme().clone();
        let active_id = self.active_thread_id();
        let active_protocol = self.protocol_for_thread(&active_id);
        let title = self.data.threads.iter().find(|t| t.id == active_id)
            .map(|t| thread_display_title(language, t, active_protocol))
            .filter(|title| !title.is_empty()).unwrap_or_else(|| active_id.clone());
        let overlay = self.wide_chat && width < px(OVERLAY_WORKSPACE);
        let stacked = overlay && width < px(STACKED_HEADER);
        let available = if self.wide_chat && !overlay {
            width - team_list_width(width, self.discussion_sidebar.collapsed)
        } else {
            width
        };
        let protocol_width = ((available - px(16.)) * 0.35).min(px(160.));
        let status_bar = active_protocol.map(|proto| {
            let (status_dot, short_status) = if proto.state == "aborted" {
                (theme.muted_foreground, "中止")
            } else if proto.is_terminal() {
                (theme.success, "完成")
            } else if proto.paused {
                (theme.warning, "暂停")
            } else {
                (theme.primary, "协作")
            };
            let progress = format::protocol_progress_line(language, Some(proto), &self.data.members);
            let capsule_bg = Self::protocol_capsule_background(status_dot);
            Button::new("teams-chat-protocol-status")
                .small()
                .h_auto()
                .py_0p5()
                .px_2()
                .rounded(px(12.))
                .custom(gpui_component::button::ButtonCustomVariant::new(cx)
                    .color(capsule_bg)
                    .foreground(theme.secondary_foreground)
                    .hover(status_dot.opacity(0.22))
                    .active(status_dot.opacity(0.28)))
                .min_w_0()
                .max_w(protocol_width)
                .aria_label(progress.clone())
                .tooltip(progress.clone())
                .debug_selector(|| "teams-chat-protocol-status".to_owned())
                .child(div().size(px(7.)).rounded_full().flex_shrink_0().bg(status_dot))
                .child(div().flex_1().min_w_0().truncate().text_xs()
                    .child(if overlay { short_status.to_owned() } else { progress.clone() }))
                .dropdown_menu(move |menu, _, _| {
                    let progress = progress.clone();
                    menu.item(PopupMenuItem::element(move |_, _| {
                        div().max_w(px(300.)).whitespace_normal().child(progress.clone())
                    }))
                })
        });

        let mut team = overlay.then(|| h_flex().min_w_0().gap_1()
            .max_w(if stacked { gpui::relative(1.) } else { gpui::relative(0.42) })
            .child(self.workspace_team_switcher(true, cx))
            .children(self.data.project.as_ref().and_then(|project| self.workspace_team_control(project, cx))));
        let channel_tip = title.clone();
        let row = h_flex().w_full().min_w_0().gap_1().items_center()
            .debug_selector(|| "teams-chat-header-channel".into())
            .when(!self.wide_chat, |bar| bar.child(
                Button::new("chat-back").small().ghost()
                    .label(language.text(Message::WorkspaceTeamsChatBack))
                    .debug_selector(|| "teams-chat-back".into())
                    .on_click(cx.listener(|panel, _, _, cx| {
                        panel.clear_chat_details(cx);
                        panel.in_conversation = false;
                        cx.notify();
                    })),
            ))
            .children(if stacked { None } else { team.take() })
            .child(div().flex_1().min_w_0().when_else(active_id == "general", |slot| {
                slot.child(self.general_title_button(title.clone(), cx))
            }, |slot| {
                let (title_size, title_line, title_weight) = Self::channel_title_style(&theme);
                slot.child(div().id("teams-chat-channel-title").min_w_0().truncate()
                    .tab_index(0).aria_label(title.clone())
                    .text_size(title_size)
                    .line_height(title_line)
                    .font_weight(title_weight)
                    .focus(|style| style.text_color(theme.primary))
                    .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(channel_tip.clone()).build(window, cx))
                    .child(format!("# {title}")))
            }))
            .children(status_bar)
            .children(self.pending_held_button(cx))
            .child(self.render_activity_capsule(available, cx))
            .child(self.render_chat_detail_trigger(cx));
        v_flex().w_full().min_w_0().debug_selector(|| "teams-chat-header".into())
            .children(team)
            .child(row)
            .into_any_element()
    }

    fn render_conversation(&mut self, composer_width: gpui::Pixels, cx: &mut Context<'_, Self>) -> gpui::AnyElement {
        let show_model_badge =
            self.wide_chat && composer_width >= px(chat_feed::MODEL_BADGE_MIN_WIDTH);
        self.sync_chat_feed_inner(Some(show_model_badge), cx);
        let feed = self.chat_feed.clone().expect("chat feed initialized above");
        let latest = feed.read(cx).model().latest();
        let rendered_tail = feed.read(cx).model().tail();
        // The feed owns the scroll container, so its cached layout has a definite
        // viewport size instead of needing content measurement.
        let feed_element =
            feed.clone().cached(gpui::StyleRefinement::default().flex_1().min_h_0().w_full());
        let theme = cx.theme();
        let theme_secondary = theme.secondary;
        let theme_secondary_foreground = theme.secondary_foreground;
        let jump_bg = theme.popover;
        let jump_fg = theme.popover_foreground;
        let jump_border = theme.border;
        let jump_accent = theme.primary;
        let font = theme.font_size;
        let active_protocol = self.protocol_for_thread(&self.active_thread_id()).cloned();
        let toast_visible = self
            .feedback
            .as_ref()
            .is_some_and(|f| matches!(f.notice, Some(Message::WorkspaceTeamsChatSent)));
        self.prepare_chat_scroll(latest.clone(), &feed, cx);
        let jump_visible = self.chat_jump_visible;
        let unseen = self.chat_unseen_count;
        let jump_label = if unseen > 0 { format!("↓ {unseen}") } else { "↓".to_owned() };
        let jump_tip = if unseen > 0 {
            format!("回到底部（{unseen} 条新消息）")
        } else {
            "回到底部".to_owned()
        };
        let jump_bottom = if toast_visible { px(42.0) } else { px(8.0) };
        let stream = v_flex()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(feed_element)
            .when(toast_visible, |layer| {
                layer.child(
                    div()
                        .absolute()
                        .bottom_2()
                        .right_3()
                        .rounded_md()
                        .bg(theme_secondary)
                        .px_2()
                        .py_1()
                        .text_size(font * (12. / 14.))
                        .line_height(font * (16. / 14.))
                        .text_color(theme_secondary_foreground)
                        .debug_selector(|| "teams-chat-toast".into())
                        .child("✓ 已发送"),
                )
            })
            .when(jump_visible, |layer| {
                layer.child(
                    div()
                        .id("teams-chat-jump-bottom")
                        .debug_selector(|| "teams-chat-jump-bottom".into())
                        .absolute()
                        .right_3()
                        .bottom(jump_bottom)
                        .h(px(28.0))
                        .px_3()
                        .rounded_full()
                        .flex()
                        .items_center()
                        .gap_1()
                        .bg(jump_bg)
                        .text_color(jump_fg)
                        .border_1()
                        .border_color(jump_border)
                        .text_size(font * (12. / 14.))
                        .line_height(font * (16. / 14.))
                        .cursor_pointer()
                        .aria_label(jump_tip.clone())
                        .tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(jump_tip.clone())
                                .build(window, cx)
                        })
                        .hover(|style| style.border_color(jump_accent))
                        .on_click(cx.listener(|panel, _, _, cx| {
                            panel.jump_chat_to_bottom(cx);
                        }))
                        .child(jump_label),
                )
            });

        let element = v_flex()
            .size_full()
            .min_h_0()
            .gap_2()
            .debug_selector(|| "teams-view-messages".to_owned())
            .child(stream)
            .when_some(self.collaboration_capsule(composer_width, cx), |view, capsule| {
                view.child(h_flex().w_full().min_w_0().flex_shrink_0().child(capsule))
            })
            .child(self.render_group_chat_composer(&feed, active_protocol.as_ref(), composer_width, cx))
            .into_any_element();
        self.maybe_advance_thread_read(rendered_tail, cx);
        element
    }

    fn render_group_chat_composer(
        &self,
        feed: &Entity<chat_feed::ChatFeed>,
        active_protocol: Option<&ThreadProtocol>,
        composer_width: gpui::Pixels,
        cx: &mut Context<'_, Self>,
    ) -> gpui::AnyElement {
        use gpui_component::menu::PopupMenuItem;

        let thumbnails = feed.read(cx).draft_thumbnails.clone();
        let files = self.data.project.as_ref().and_then(|project| {
            let root = Path::new(&project.root);
            let wsl_distro =
                wsl_distro_for(project.runtime.as_deref(), project.wsl_distro.as_deref());
            let images: Vec<_> = self
                .chat_files
                .iter()
                .filter(|file| chat_files::is_image_attachment(file))
                .cloned()
                .collect();
            thumbnails.retain(&images, root, wsl_distro);
            if self.chat_files.is_empty() {
                return None;
            }
            let panel = cx.entity().downgrade();
            let thread = self.active_thread_id();
            Some(chat_feed::attachment_tiles(
                &self.chat_files,
                (&project.id, root, wsl_distro),
                chat_feed::AttachmentLocation::Draft { thread: &thread, sending: self.chat_sending },
                &thumbnails,
                &panel,
                cx,
            ))
        });
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let font = theme.font_size;
        let meta_size = font * (12. / 14.);
        let meta_line = font * (16. / 14.);
        let draft = self.chat_draft.clone();
        let candidates = draft.candidates.clone();
        let picker_open = draft.picker_open;
        let joint_mode = chat_joint::effective_mode(self.multi_mention_default, self.draft_joint_override);
        let show_joint_mode = chat_joint::explicit_recipient_count(&draft.mentioned) >= 2;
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
            .id("teams-chat-composer")
            .focusable()
            .gap_1()
            .px_2()
            .pb_2()
            .rounded_md()
            .border_2()
            .border_color(gpui::transparent_black())
            .in_focus(|style| style.border_color(theme.ring))
            .bg(crate::gpui_shell::theme::teams_persistent_surface(
                theme.group_box,
                crate::gpui_shell::theme::TEAMS_COMPOSER_MIN_ALPHA,
                cx,
            ))
            .text_color(theme.group_box_foreground)
            .text_size(theme.font_size)
            .line_height(theme.font_size * (22. / 14.))
            // submit_on_enter emits PressEnter and bubbles the action. Consume it
            // here so the host cannot also insert a newline into a mention or draft.
            .on_action(|_: &gpui_component::input::Enter, _, cx| cx.stop_propagation())
            .capture_action(cx.listener(|panel, _: &gpui_component::input::Paste, _, cx| panel.paste_chat_files(cx)))
            .debug_selector(|| "teams-chat-composer".to_owned())
            .flex_shrink_0()
            .child(
                h_flex().id("teams-chat-resize").w_full().h(px(10.)).items_center().justify_center()
                    .debug_selector(|| "teams-chat-resize".into())
                    .cursor_row_resize().rounded_md()
                    .hover(|s| s.bg(theme.secondary))
                    .active(|s| s.bg(theme.list_active))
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
            // Escape closes the caret's mention picker before clearing a quote.
            .capture_action(cx.listener(|panel, _: &gpui_component::input::Escape, window, cx| {
                super::chat_workspace::consume_composition_escape(panel.chat_input.as_ref(), window, cx);
            }))
            .on_action(cx.listener(|panel, _: &gpui_component::input::Escape, _, cx| {
                if panel.dismiss_mention_picker(cx) {
                    cx.stop_propagation();
                } else if panel.reply.take().is_some() {
                    if panel.release_deferred_follow(cx) {
                        panel.start_fetch(cx);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            // While the picker is open Tab confirms the highlighted candidate and is
            // consumed even with zero matches, so it never sends or moves focus.
            // Closed pickers keep the input's original IndentInline binding.
            .when(picker_open, |column| {
                column.capture_action(cx.listener(
                    |panel, _: &gpui_component::input::IndentInline, window, cx| {
                        cx.stop_propagation();
                        panel.accept_mention_candidate(window, cx);
                        cx.notify();
                    },
                ))
            })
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
                .child(div().flex_1().min_w_0().truncate()
                    .text_size(meta_size).line_height(meta_line).child(line.clone()))
                .child(Button::new("cancel-reply").small().ghost().label("×").on_click(cx.listener(|panel, _, _, cx| {
                    panel.reply = None;
                    if panel.release_deferred_follow(cx) {
                        panel.start_fetch(cx);
                    }
                    cx.notify();
                })))))
            // A recalled message never overwrites an unsent draft: the user picks
            // between merging the recovered text or keeping the current draft.
            .when_some(self.undo_merge.as_ref(), |column, pending| column.child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .debug_selector(|| "teams-undo-merge".to_owned())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(meta_size)
                            .line_height(meta_line)
                            .child(format!(
                                "草稿已有内容，撤销的内容不会覆盖：{}",
                                single_line_preview(&pending.text)
                            )),
                    )
                    .child(
                        Button::new("undo-merge-keep")
                            .small()
                            .ghost()
                            .label("保留当前草稿")
                            .debug_selector(|| "teams-undo-merge-keep".to_owned())
                            .on_click(cx.listener(|panel, _, _, cx| panel.dismiss_pending_restore(cx))),
                    )
                    .child(
                        Button::new("undo-merge-apply")
                            .small()
                            .label("合并到草稿")
                            .debug_selector(|| "teams-undo-merge-apply".to_owned())
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.merge_pending_restore(window, cx)
                            })),
                    ),
            ));
        if let Some(files) = files {
            composer = composer.child(div()
                .id("teams-draft-attachments")
                .max_h(px(100.))
                .overflow_y_scroll()
                .child(files));
        }
        if !draft.mentioned.is_empty() {
            let recipients: Vec<_> = draft.mentioned.iter().map(|id| {
                if id == "all" {
                    "@所有人".to_owned()
                } else {
                    let label = self.data.members.iter().find(|member| &member.id == id)
                        .map(format::member_name).unwrap_or_else(|| id.clone());
                    format!("@{label}")
                }
            }).collect();
            let stacked = composer_width < px(440.);
            let visible = recipients.len().min(if stacked || show_joint_mode { 1 } else { 2 });
            let mut summary = h_flex().gap_1().flex_1().min_w_0()
                .debug_selector(|| "teams-chat-recipients".into())
                .child(div().flex_1().min_w_0().truncate().text_size(meta_size).line_height(meta_line)
                    .child(recipients[..visible].join("、")));
            if recipients.len() > visible {
                summary = summary.child(
                    Button::new("teams-chat-recipients-more").xsmall().ghost().flex_shrink_0()
                        .label(format!("+{}", recipients.len() - visible))
                        .aria_label("查看全部收件人")
                        .dropdown_menu(move |menu, _, _| {
                            let names = recipients.join("、");
                            menu.item(PopupMenuItem::element(move |_, _| {
                                div().max_w(px(300.)).whitespace_normal().child(names.clone())
                            }))
                        })
                );
            }
            let modes = show_joint_mode.then(|| {
                let joint = joint_mode == MultiMentionDefault::Joint;
                h_flex().gap_1().flex_shrink_0()
                    .debug_selector(|| "teams-joint-switch".to_owned())
                    .child(selectors::selectable_chip("teams-joint-separate", !joint)
                        .debug_selector(|| "teams-joint-separate".to_owned())
                        .label("分别通知")
                        .tooltip("分别通知每位成员，各自处理")
                        .on_click(cx.listener(|panel, _, _, cx| {
                            panel.choose_joint_mode(MultiMentionDefault::Separate, cx);
                        })))
                    .child(selectors::selectable_chip("teams-joint-joint", joint)
                        .debug_selector(|| "teams-joint-joint".to_owned())
                        .label("联合处理")
                        .tooltip("一起审查，通过后统一提交")
                        .on_click(cx.listener(|panel, _, _, cx| {
                            panel.choose_joint_mode(MultiMentionDefault::Joint, cx);
                        })))
            });
            composer = if stacked {
                composer.child(v_flex().w_full().min_w_0().gap_1().child(summary).children(modes))
            } else {
                composer.child(h_flex().w_full().min_w_0().gap_1().child(summary).children(modes))
            };
        }
        // The picker attaches to the input's top edge and follows its width.
        let picker = picker_open.then(|| {
            let mut list = v_flex()
                .p_1()
                .gap_1()
                .bg(theme.popover)
                .text_color(theme.popover_foreground)
                .rounded(theme.radius_lg);
            if candidates.is_empty() {
                list = list.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_size(meta_size)
                        .line_height(meta_line)
                        .debug_selector(|| "teams-mention-empty".to_owned())
                        .child("没有匹配的成员"),
                );
            }
            let mut members_header = false;
            for (index, candidate) in candidates.iter().enumerate() {
                if !candidate.all && !members_header {
                    members_header = true;
                    list = list.child(
                        div()
                            .px_2()
                            .pt_1()
                            .text_size(meta_size)
                            .line_height(meta_line)
                            .child("会话内成员"),
                    );
                }
                let selected = index == self.mention_index;
                let selector = format!("teams-mention-{}", candidate.id);
                let row_selector = selector.clone();
                let checked_selector = format!("{selector}-checked");
                let avatar_selector = format!("teams-mention-avatar-{}", candidate.id);
                let id = candidate.id.clone();
                let member = self.data.members.iter().find(|m| m.id == candidate.id);
                let name = chat_mentions::candidate_label(candidate, &self.data.members);
                let detail = if candidate.all {
                    candidate.role.clone()
                } else if candidate.role.trim().is_empty() || candidate.role.trim() == candidate.id {
                    "成员".to_owned()
                } else {
                    candidate.role.clone()
                };
                let badge = if candidate.all {
                    div()
                        .flex_shrink_0()
                        .size(px(22.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(theme.primary.opacity(0.15))
                        .text_size(meta_size)
                        .line_height(meta_line)
                        .child("全")
                } else {
                    member_identity::avatar(&candidate.id, 22.0)
                        .debug_selector(move || avatar_selector.clone())
                };
                list = list.child(
                    h_flex()
                        .id(SharedString::from(row_selector.clone()))
                        .debug_selector(move || row_selector.clone())
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .when(selected, |row| row.bg(theme.primary.opacity(0.18)))
                        .when(!selected, |row| row.hover(|row| row.bg(theme.secondary)))
                        .on_click(cx.listener(move |panel, _, window, cx| {
                            panel.insert_mention(&id, window, cx)
                        }))
                        .child(badge)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(div().truncate().text_size(font * (13. / 14.))
                                    .line_height(font * (20. / 14.))
                                    .font_weight(gpui::FontWeight::MEDIUM).child(name))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(meta_size)
                                        .line_height(meta_line)
                                        .child(detail),
                                ),
                        )
                        .when(selected, |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(font * (11. / 14.))
                                    .line_height(meta_line)
                                    .debug_selector(move || checked_selector.clone())
                                    .child("↵"),
                            )
                        }),
                );
            }
            // Keep positioning and hit testing on the scroll container itself.
            gpui::deferred(
                div()
                    .id("teams-mention-list")
                    .debug_selector(|| "teams-mention-list".to_owned())
                    .absolute()
                    .bottom(gpui::relative(1.))
                    .left_0()
                    .w_full()
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .occlude()
                    .bg(theme.popover)
                    .text_color(theme.popover_foreground)
                    .border_1()
                    .border_color(theme.border)
                    .rounded(theme.radius_lg)
                    .shadow_sm()
                    .child(list),
            )
            .into_any_element()
        });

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
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .debug_selector(|| "teams-chat-input".to_owned())
                        .children(picker)
                        .child(
                            Input::new(input)
                                .appearance(false)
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
    assert_eq!(
        chat_mentions::mention_query(text, "请 @dev @p".len()).map(|q| q.term),
        Some("p".to_owned())
    );
    assert!(chat_mentions::mention_query(text, text.len()).is_none());
    assert!(chat_mentions::mention_query("a@b", 3).is_none());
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
