//! The panel's single inline banner: one pending message, replaced by the next
//! action so stale errors never pile up above the body. Every legacy
//! `teams-*-error` selector is kept as a per-source alias of this one banner.

use super::*;

const DISMISS_AFTER: Duration = Duration::from_millis(3000);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FeedbackKind {
    #[allow(dead_code)] // reserved: the banner styles info the same as a notice
    Info,
    Warn,
    Success,
    Error,
}

/// Which action produced the banner. Also selects the legacy debug selector so
/// older tests keep finding the message after the merge into one banner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FeedbackSource {
    Decision,
    ApprovalRecovery,
    Control,
    Restart,
    QuotaRetry,
    Bind,
    Stop,
    Approval,
    Chat,
    Member,
    Notice,
    Snapshot,
}

pub(super) struct Feedback {
    pub(super) kind: FeedbackKind,
    pub(super) source: FeedbackSource,
    pub(super) detail: String,
    pub(super) notice: Option<Message>,
    seq: u64,
}

impl TeamsPanel {
    pub(super) fn new_feedback(
        &mut self,
        kind: FeedbackKind,
        source: FeedbackSource,
        detail: String,
        notice: Option<Message>,
    ) -> Feedback {
        self.feedback_seq = self.feedback_seq.wrapping_add(1);
        Feedback {
            kind,
            source,
            detail,
            notice,
            seq: self.feedback_seq,
        }
    }

    pub(super) fn clear_feedback(&mut self, cx: &mut Context<Self>) {
        if self.feedback.is_some() {
            self.feedback = None;
            cx.notify();
        }
    }

    pub(super) fn feedback_error(&mut self, source: FeedbackSource, detail: String) {
        self.feedback = Some(self.new_feedback(FeedbackKind::Error, source, detail, None));
    }

    /// Success notices disappear after a few seconds so a finished action does
    /// not keep a strip of chrome above the body.
    pub(super) fn feedback_success(&mut self, message: Message, cx: &mut Context<Self>) {
        let feedback = self.new_feedback(
            FeedbackKind::Success,
            FeedbackSource::Notice,
            String::new(),
            Some(message),
        );
        let seq = feedback.seq;
        self.feedback = Some(feedback);
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DISMISS_AFTER).await;
            let _ = this.update(cx, |panel, cx| {
                if panel.generation != generation {
                    return;
                }
                if panel.feedback.as_ref().is_some_and(|feedback| feedback.seq == seq) {
                    panel.feedback = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn feedback_warn(&mut self, detail: String, cx: &mut Context<Self>) {
        self.feedback =
            Some(self.new_feedback(FeedbackKind::Warn, FeedbackSource::Control, detail, None));
        cx.notify();
    }
}

pub(super) fn feedback_text(language: crate::display::UiLanguage, feedback: &Feedback) -> String {
    if let Some(notice) = feedback.notice {
        return language.text(notice).to_owned();
    }
    match feedback.source {
        FeedbackSource::Decision => language.format(
            Message::WorkspaceTeamsApprovalFailed,
            &[("error", &feedback.detail)],
        ),
        FeedbackSource::ApprovalRecovery => language.format(
            Message::WorkspaceTeamsApprovalRecoverFailed,
            &[("error", &feedback.detail)],
        ),
        FeedbackSource::Control => language.format(
            Message::WorkspaceTeamsControlFailed,
            &[("error", &feedback.detail)],
        ),
        FeedbackSource::QuotaRetry => language.format(
            Message::WorkspaceTeamsQuotaRetryFailed,
            &[("detail", &feedback.detail)],
        ),
        FeedbackSource::Restart => language.format(
            Message::WorkspaceTeamsRestartFailed,
            &[("detail", &feedback.detail)],
        ),
        FeedbackSource::Bind => language.format(
            Message::WorkspaceTeamsBindFailed,
            &[("detail", &feedback.detail)],
        ),
        FeedbackSource::Stop => language.format(
            Message::WorkspaceTeamsStopFailed,
            &[("detail", &feedback.detail)],
        ),
        FeedbackSource::Approval => language.format(
            Message::WorkspaceTeamsApprovalControlFailed,
            &[("error", &feedback.detail)],
        ),
        FeedbackSource::Chat => language.format(
            Message::WorkspaceTeamsChatFailed,
            &[("error", &feedback.detail)],
        ),
        FeedbackSource::Member => language.format(
            Message::WorkspaceTeamsMemberActionFailed,
            &[("error", &feedback.detail)],
        ),
        FeedbackSource::Notice | FeedbackSource::Snapshot => feedback.detail.clone(),
    }
}
