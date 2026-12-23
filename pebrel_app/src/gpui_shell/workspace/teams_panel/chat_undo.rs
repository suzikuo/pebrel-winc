//! Undo-send for own chat messages: revocability, per-recipient outcome
//! summaries, and restoring recalled content into the draft without ever
//! overwriting an unsent draft the user already typed.

use super::*;

/// Only plain human chat turns can be recalled; system notices and alerts are
/// not the user's own outgoing message.
const RECALLABLE_KINDS: &[&str] = &["", "chat", "reply", "steer"];

pub(super) fn is_own_message(message: &TeamMessage) -> bool {
    matches!(message.from_id.as_str(), "human" | "user")
}

fn receipt_states(message: &TeamMessage) -> std::collections::BTreeMap<String, String> {
    message
        .receipts_json
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default()
}

pub(super) fn is_revoked(message: &TeamMessage) -> bool {
    if message.revoked_at.is_some() || message.status == "revoked" {
        return true;
    }
    let receipts = receipt_states(message);
    !receipts.is_empty() && receipts.values().all(|state| state == "revoked")
}

pub(super) fn can_revoke(message: &TeamMessage) -> bool {
    is_own_message(message)
        && !is_revoked(message)
        && RECALLABLE_KINDS.contains(&message.kind.trim().to_ascii_lowercase().as_str())
}

pub(super) fn can_restore(message: &TeamMessage) -> bool {
    is_own_message(message) && is_revoked(message)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub(super) struct RevokeOutcome {
    #[serde(default)]
    pub member_id: String,
    #[serde(default)]
    pub outcome: String,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
struct RevokeRecord {
    #[serde(default)]
    outcomes: Vec<RevokeOutcome>,
}

pub(super) fn revoke_outcomes(message: &TeamMessage) -> Vec<RevokeOutcome> {
    message
        .revoke_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<RevokeRecord>(raw).ok())
        .map(|record| record.outcomes)
        .unwrap_or_default()
}

pub(super) fn outcome_label(outcome: &str) -> &'static str {
    match outcome {
        "revoked" => "已撤销",
        "stop_requested" => "已请求停止",
        "stop_failed" => "停止失败",
        "completed" => "已完成",
        _ => "已记录",
    }
}

/// One line that reports each recipient's real outcome: withdrawn from the
/// queue, stop requested, stop failed, or already completed. Returns `None`
/// for messages without a recorded recall result.
pub(super) fn revoke_summary(message: &TeamMessage) -> Option<String> {
    let outcomes = revoke_outcomes(message);
    if outcomes.is_empty() {
        return None;
    }
    let mut groups: Vec<(&'static str, Vec<String>)> = Vec::new();
    for entry in outcomes {
        let label = outcome_label(&entry.outcome);
        let member = match (entry.member_id.trim(), entry.detail.as_deref()) {
            ("", _) => "成员".to_owned(),
            (id, Some(detail)) if entry.outcome == "stop_failed" => format!("{id}（{detail}）"),
            (id, _) => id.to_owned(),
        };
        match groups.iter_mut().find(|(existing, _)| *existing == label) {
            Some((_, members)) => members.push(member),
            None => groups.push((label, vec![member])),
        }
    }
    Some(
        groups
            .into_iter()
            .map(|(label, members)| format!("{label}：{}", members.join("、")))
            .collect::<Vec<_>>()
            .join(" · "),
    )
}

pub(super) fn has_stop_failure(message: &TeamMessage) -> bool {
    revoke_outcomes(message).iter().any(|entry| entry.outcome == "stop_failed")
}

/// Content recovered from a recalled message, ready to become a draft.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct PendingRestore {
    pub message_id: String,
    pub text: String,
    pub attachments: Vec<String>,
    pub reply: Option<(String, String)>,
}

/// Rebuilds the draft text with the original recipients: an explicit member
/// target or the broadcast mention is restored when the body does not already
/// mention it.
pub(super) fn restore_text(message: &TeamMessage) -> String {
    let body = message.body.trim().to_owned();
    let to = message.to_id.trim();
    let has_token = |token: &str| body.split_whitespace().any(|word| word == token);
    let prefix = if matches!(to, "" | "all" | "human" | "user" | "system") {
        if to == "all" && !has_token("@all") && !has_token("@全员") && !has_token("@所有人") {
            Some("@all ".to_owned())
        } else {
            None
        }
    } else if has_token(&format!("@{to}")) {
        None
    } else {
        Some(format!("@{to} "))
    };
    match prefix {
        Some(prefix) => format!("{prefix}{body}"),
        None => body,
    }
}

/// Merges recalled text into an existing unsent draft without discarding it.
pub(super) fn merge_text(existing: &str, incoming: &str) -> String {
    let incoming = incoming.trim();
    if existing.trim().is_empty() {
        return incoming.to_owned();
    }
    if existing.contains(incoming) {
        return existing.to_owned();
    }
    format!("{}\n{}", existing.trim_end(), incoming)
}

impl TeamsPanel {
    /// Applies a daemon-returned message to both cached lists (replace by id,
    /// otherwise append to the active thread) so revoke state shows at once.
    pub(super) fn merge_message(&mut self, message: TeamMessage) {
        let mut replaced = false;
        for list in [&mut self.data.recent_messages, &mut self.data.thread_messages] {
            for existing in list.iter_mut() {
                if existing.id == message.id {
                    *existing = message.clone();
                    replaced = true;
                }
            }
        }
        if !replaced {
            let active = self.active_thread_id();
            if message.thread_id == active || (active == "general" && message.thread_id.is_empty()) {
                self.data.thread_messages.push(message.clone());
            }
            self.data.recent_messages.push(message);
        }
    }

    pub(super) fn restore_payload(
        &self,
        message: &TeamMessage,
        language: crate::i18n::UiLanguage,
    ) -> PendingRestore {
        let reply = message.reply_to.as_deref().and_then(|id| {
            self.data
                .recent_messages
                .iter()
                .chain(self.data.thread_messages.iter())
                .find(|candidate| candidate.id == id)
                .map(|source| {
                    (
                        source.id.clone(),
                        super::chat::quote(
                            &participant_label(language, &self.data.members, &source.from_id),
                            &source.body,
                        ),
                    )
                })
        });
        PendingRestore {
            message_id: message.id.clone(),
            text: restore_text(message),
            attachments: message.attachments.clone(),
            reply,
        }
    }

    fn apply_restore(
        &mut self,
        restore: PendingRestore,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(input) = self.chat_input.clone() {
            input.update(cx, |state, cx| {
                state.set_value(restore.text.clone(), window, cx);
                state.focus(window, cx);
            });
        }
        for file in restore.attachments {
            if !self.chat_files.contains(&file) {
                self.chat_files.push(file);
            }
        }
        self.sync_draft_refs(cx);
        if self.reply.is_none() {
            self.reply = restore.reply;
        }
        self.mention_index = 0;
        self.mention_dismissed = None;
        self.refresh_chat_draft(cx);
    }

    /// 「继续编辑」: restores body, attachments, reply and recipients into the
    /// composer. An empty draft is filled directly; a non-empty draft is kept
    /// and the user chooses merge or keep.
    pub(super) fn restore_revoked_draft(
        &mut self,
        message: TeamMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !can_restore(&message) {
            return;
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        let restore = self.restore_payload(&message, language);
        let draft_text = self
            .chat_input
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        if draft_text.is_empty() && self.chat_files.is_empty() {
            self.undo_merge = None;
            self.apply_restore(restore, window, cx);
        } else {
            self.undo_merge = Some(restore);
        }
        cx.notify();
    }

    pub(super) fn merge_pending_restore(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.undo_merge.take() else { return };
        let existing = self
            .chat_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let merged = merge_text(&existing, &pending.text);
        self.apply_restore(
            PendingRestore { text: merged, ..pending },
            window,
            cx,
        );
        cx.notify();
    }

    pub(super) fn dismiss_pending_restore(&mut self, cx: &mut Context<Self>) {
        if self.undo_merge.take().is_some() {
            cx.notify();
        }
    }

    /// 「撤销」: asks the daemon to withdraw queued recipients and interrupt the
    /// active turn bound to this message, then shows the real per-recipient
    /// outcome. Re-entry guarded; repeated clicks are idempotent server-side.
    pub(super) fn revoke_chat_message(
        &mut self,
        message: TeamMessage,
        cx: &mut Context<Self>,
    ) {
        if !can_revoke(&message) || self.revoking_messages.contains(&message.id) {
            return;
        }
        if !self.online
            || self.data.daemon_offline
            || self.data.approval_config.daemon_offline
        {
            self.feedback_error(FeedbackSource::Chat, "daemon_offline".to_owned());
            cx.notify();
            return;
        }
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        self.revoking_messages.insert(message.id.clone());
        let revoke = self.revoke_message_fn.clone();
        let id = message.id.clone();
        let request_id = id.clone();
        let generation = self.generation;
        let task =
            cx.background_executor().spawn(async move { (revoke)(&project_id, &request_id) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.revoking_messages.remove(&id);
                if panel.generation != generation {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(updated) => {
                        let summary = revoke_summary(&updated).unwrap_or_else(|| "已撤销".to_owned());
                        let failed = has_stop_failure(&updated);
                        panel.merge_message(updated);
                        panel.feedback = Some(panel.new_feedback(
                            if failed { FeedbackKind::Warn } else { FeedbackKind::Success },
                            FeedbackSource::Notice,
                            if failed {
                                format!("消息已撤销；{summary}")
                            } else {
                                format!("消息已撤销（{summary}）")
                            },
                            None,
                        ));
                        panel.start_fetch(cx);
                    }
                    Err(detail) => {
                        panel.feedback_error(FeedbackSource::Chat, detail);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own(to_id: &str, body: &str) -> TeamMessage {
        TeamMessage {
            id: "msg-1".into(),
            from_id: "human".into(),
            to_id: to_id.into(),
            kind: "chat".into(),
            body: body.into(),
            status: "queued".into(),
            ..Default::default()
        }
    }

    #[test]
    fn only_own_plain_messages_can_be_revoked_until_recalled() {
        let mut message = own("dev", "请处理");
        assert!(can_revoke(&message));
        assert!(!can_restore(&message));
        message.revoked_at = Some("2026-12-18T10:00:00Z".into());
        assert!(!can_revoke(&message));
        assert!(can_restore(&message));

        let mut alert = own("dev", "通知");
        alert.kind = "alert".into();
        assert!(!can_revoke(&alert));
        let mut member = own("dev", "成员消息");
        member.from_id = "dev".into();
        assert!(!can_revoke(&member));

        let mut broadcast = own("all", "一起看");
        broadcast.receipts_json = Some(r#"{"dev":"revoked","pm":"revoked"}"#.into());
        assert!(is_revoked(&broadcast));
        broadcast.receipts_json = Some(r#"{"dev":"revoked","pm":"delivered"}"#.into());
        assert!(!is_revoked(&broadcast));
    }

    #[test]
    fn summary_groups_real_outcomes_and_keeps_failure_detail() {
        let mut message = own("all", "@dev @pm @qa 一起看");
        message.revoked_at = Some("now".into());
        assert_eq!(revoke_summary(&message), None);
        message.revoke_json = Some(
            r#"{"actor":"human","outcomes":[
                {"member_id":"dev","outcome":"revoked"},
                {"member_id":"pm","outcome":"stop_requested"},
                {"member_id":"qa","outcome":"completed"},
                {"member_id":"ops","outcome":"stop_failed","detail":"send_key_failed"}]}"#
                .into(),
        );
        assert_eq!(
            revoke_summary(&message).unwrap(),
            "已撤销：dev · 已请求停止：pm · 已完成：qa · 停止失败：ops（send_key_failed）"
        );
        assert!(has_stop_failure(&message));
        assert_eq!(outcome_label("stop_requested"), "已请求停止");
    }

    #[test]
    fn restore_keeps_body_and_rebuilds_recipients() {
        assert_eq!(restore_text(&own("dev", "请处理")), "@dev 请处理");
        assert_eq!(restore_text(&own("dev", "@dev 请处理")), "@dev 请处理");
        assert_eq!(restore_text(&own("all", "@all 通知")), "@all 通知");
        assert_eq!(restore_text(&own("all", "@全员 通知")), "@全员 通知");
        assert_eq!(restore_text(&own("all", "通知大家")), "@all 通知大家");
        assert_eq!(restore_text(&own("human", "收到")), "收到");
    }

    #[test]
    fn merge_never_overwrites_the_existing_draft() {
        assert_eq!(merge_text("", "撤销内容"), "撤销内容");
        assert_eq!(merge_text("  ", "撤销内容"), "撤销内容");
        assert_eq!(merge_text("已写草稿", "撤销内容"), "已写草稿\n撤销内容");
        assert_eq!(merge_text("已写草稿\n撤销内容", "撤销内容"), "已写草稿\n撤销内容");
    }
}
