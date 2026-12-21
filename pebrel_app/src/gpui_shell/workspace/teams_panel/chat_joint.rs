//! Pure joint-review presentation and multi-mention send rules.
//!
//! The composer decides whether a message has two or more explicit recipients
//! and whether this message uses the saved default or a temporary override.
//! The chat transcript renders the server's per-message collaboration record.

use super::format;
use crate::teams::{JointReview, Member};
use pebrel_settings::MultiMentionDefault;

pub(super) fn explicit_recipient_count(mentioned: &[String]) -> usize {
    mentioned.iter().filter(|id| id.as_str() != "all").count()
}

pub(super) fn effective_mode(
    saved: MultiMentionDefault,
    draft_override: Option<MultiMentionDefault>,
) -> MultiMentionDefault {
    draft_override.unwrap_or(saved)
}

pub(super) fn sends_joint(
    saved: MultiMentionDefault,
    draft_override: Option<MultiMentionDefault>,
    mentioned: &[String],
) -> bool {
    explicit_recipient_count(mentioned) >= 2
        && effective_mode(saved, draft_override) == MultiMentionDefault::Joint
}

fn member_name(members: &[Member], id: &str) -> String {
    members
        .iter()
        .find(|member| member.id == id)
        .map(|member| format::member_name(member).to_owned())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| id.to_owned())
}

fn waiting_member(members: &[Member], id: &str) -> String {
    let availability = members.iter().find(|member| member.id == id).and_then(|member| {
        if member.state == "offline" || member.on_leave {
            Some("离线")
        } else if member.state == "running" || member.current_job_id.is_some() {
            Some("忙碌")
        } else {
            None
        }
    });
    match availability {
        Some(state) => format!("{}（{state}）", member_name(members, id)),
        None => member_name(members, id),
    }
}

pub(super) fn state_label(review: &JointReview) -> &'static str {
    match review.state.as_str() {
        "enqueued" => "已入池",
        "cancelled" => "已撤销",
        "changes_requested" => "存在分歧",
        "ready" => "已确认，等待入池",
        _ => "等待确认",
    }
}

pub(super) fn people_line(review: &JointReview, members: &[Member]) -> String {
    let reviewers = if review.reviewers.is_empty() {
        "无".to_owned()
    } else {
        review
            .reviewers
            .iter()
            .map(|id| member_name(members, id))
            .collect::<Vec<_>>()
            .join("、")
    };
    format!("负责人：{} · 审查者：{reviewers}", member_name(members, &review.owner_id))
}

pub(super) fn waiting_line(review: &JointReview, members: &[Member]) -> Option<String> {
    if review.waiting_on.is_empty() {
        return None;
    }
    Some(format!(
        "等待：{}",
        review
            .waiting_on
            .iter()
            .map(|id| waiting_member(members, id))
            .collect::<Vec<_>>()
            .join("、")
    ))
}

pub(super) fn dissent_line(review: &JointReview, members: &[Member]) -> Option<String> {
    if review.dissent.is_empty() {
        return None;
    }
    Some(format!(
        "存在分歧：{} 要求修改",
        review
            .dissent
            .iter()
            .map(|id| member_name(members, id))
            .collect::<Vec<_>>()
            .join("、")
    ))
}

pub(super) fn enqueued_line(review: &JointReview) -> Option<String> {
    review.job_id.as_deref().map(|job_id| format!("已入池：{job_id}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pebrel_settings::MultiMentionDefault;

    fn member(id: &str, role: &str, state: &str) -> Member {
        Member { id: id.into(), role: role.into(), state: state.into(), ..Member::default() }
    }

    #[test]
    fn only_two_or_more_explicit_members_offer_joint_handling() {
        assert_eq!(explicit_recipient_count(&["all".into()]), 0);
        assert_eq!(explicit_recipient_count(&["dev".into()]), 1);
        assert_eq!(explicit_recipient_count(&["all".into(), "dev".into()]), 1);
        assert_eq!(explicit_recipient_count(&["dev".into(), "pm".into()]), 2);
        assert!(sends_joint(
            MultiMentionDefault::Joint,
            None,
            &["dev".into(), "pm".into()],
        ));
        assert!(!sends_joint(
            MultiMentionDefault::Joint,
            Some(MultiMentionDefault::Separate),
            &["dev".into(), "pm".into()],
        ));
        assert!(!sends_joint(MultiMentionDefault::Joint, None, &["all".into()]));
        assert!(!sends_joint(MultiMentionDefault::Separate, None, &["dev".into(), "pm".into()]));
    }

    #[test]
    fn default_follows_saved_preference_until_message_override() {
        let saved = MultiMentionDefault::Separate;
        assert_eq!(effective_mode(saved, None), MultiMentionDefault::Separate);
        assert_eq!(
            effective_mode(saved, Some(MultiMentionDefault::Joint)),
            MultiMentionDefault::Joint
        );
        // The saved preference itself is never rewritten by the temporary choice.
        assert_eq!(saved, MultiMentionDefault::Separate);
    }

    #[test]
    fn review_lines_show_people_waiting_dissent_and_commit_state() {
        let members = [member("pm", "产研主管", "running"), member("dev", "研发", "offline")];
        let mut review = JointReview {
            message_id: "m1".into(),
            owner_id: "pm".into(),
            reviewers: vec!["dev".into()],
            state: "awaiting_review".into(),
            waiting_on: vec!["pm".into(), "dev".into()],
            ..JointReview::default()
        };
        assert_eq!(state_label(&review), "等待确认");
        assert_eq!(people_line(&review, &members), "负责人：产研主管 · pm · 审查者：研发 · dev");
        assert_eq!(
            waiting_line(&review, &members).unwrap(),
            "等待：产研主管 · pm（忙碌）、研发 · dev（离线）"
        );
        review.state = "changes_requested".into();
        review.dissent = vec!["dev".into()];
        assert_eq!(state_label(&review), "存在分歧");
        assert_eq!(dissent_line(&review, &members).unwrap(), "存在分歧：研发 · dev 要求修改");
        review.state = "enqueued".into();
        review.job_id = Some("job_joint_m1".into());
        assert_eq!(state_label(&review), "已入池");
        assert_eq!(enqueued_line(&review).unwrap(), "已入池：job_joint_m1");
    }
}
