//! Approval decision and delivery recovery actions for the bound team.

use super::*;

impl TeamsPanel {
    pub(super) fn decide(
        &mut self,
        project_id: String,
        approval_id: String,
        decision: ApprovalDecision,
        cx: &mut Context<Self>,
    ) {
        let lookup = (project_id.clone(), approval_id.clone());
        if self.recovering.contains(&lookup) || !self.deciding.insert(lookup.clone()) {
            return;
        }
        let Some(endpoint) = self.endpoint.clone() else {
            self.deciding.remove(&lookup);
            return;
        };
        if self
            .feedback
            .as_ref()
            .is_some_and(|feedback| feedback.source == FeedbackSource::Decision)
        {
            self.feedback = None;
        }
        let fallback = self.find_approval(&project_id, &approval_id);
        let decide_fn = self.decide_fn.clone();
        let generation = self.generation;
        let task = cx
            .background_executor()
            .spawn(async move { (decide_fn)(&endpoint, &project_id, &approval_id, decision) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.deciding.remove(&lookup);
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(outcome) => {
                        if outcome.requires_recovery() {
                            let merged = outcome.merged_approval(
                                fallback.as_ref(),
                                &lookup.0,
                                &lookup.1,
                                decision,
                            );
                            panel.store_approval(merged);
                        } else {
                            panel.remove_approval(&lookup.0, &lookup.1);
                            panel.start_fetch(cx);
                        }
                    },
                    Err(message) => panel.feedback_error(FeedbackSource::Decision, message),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn recover_approval(
        &mut self,
        project_id: String,
        approval_id: String,
        cx: &mut Context<Self>,
    ) {
        let lookup = (project_id.clone(), approval_id.clone());
        if self.deciding.contains(&lookup) || !self.recovering.insert(lookup.clone()) {
            return;
        }
        let Some(endpoint) = self.endpoint.clone() else {
            self.recovering.remove(&lookup);
            return;
        };
        let Some(approval) = self.find_approval(&project_id, &approval_id) else {
            self.recovering.remove(&lookup);
            self.start_fetch(cx);
            cx.notify();
            return;
        };
        if self.feedback.as_ref().is_some_and(|feedback| {
            matches!(feedback.source, FeedbackSource::ApprovalRecovery | FeedbackSource::Decision)
        }) {
            self.feedback = None;
        }
        let recover_fn = self.recover_fn.clone();
        let generation = self.generation;
        let task = cx
            .background_executor()
            .spawn(async move { (recover_fn)(&endpoint, &project_id, &approval) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.recovering.remove(&lookup);
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(outcome) => match outcome.resolution() {
                        ApprovalRecoveryResolution::Delivered => {
                            panel.remove_approval(&lookup.0, &lookup.1);
                            panel.feedback_success(Message::WorkspaceTeamsApprovalRecovered, cx);
                            panel.start_fetch(cx);
                        },
                        ApprovalRecoveryResolution::Converged => {
                            panel.remove_approval(&lookup.0, &lookup.1);
                            panel.feedback_success(Message::WorkspaceTeamsApprovalConverged, cx);
                            panel.start_fetch(cx);
                        },
                        ApprovalRecoveryResolution::AwaitingDecision => {
                            let synthetic = panel
                                .find_approval(&lookup.0, &lookup.1)
                                .is_some_and(|approval| approval.id.starts_with("issue:"));
                            if synthetic {
                                panel.remove_approval(&lookup.0, &lookup.1);
                            } else {
                                panel.apply_recovery_outcome(&lookup.0, &lookup.1, &outcome);
                            }
                            panel.start_fetch(cx);
                        },
                        ApprovalRecoveryResolution::Blocked => {
                            panel.apply_recovery_outcome(&lookup.0, &lookup.1, &outcome);
                            if let Some(error) = outcome.error_message() {
                                panel.feedback_error(FeedbackSource::ApprovalRecovery, error);
                            }
                        },
                    },
                    Err(message) => {
                        panel.feedback_error(FeedbackSource::ApprovalRecovery, message)
                    },
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn dismiss_approval(&mut self, project: String, approval_id: String, cx: &mut Context<Self>) {
        let key = (project, approval_id);
        let Some(approval) = self.find_approval(&key.0, &key.1) else { return };
        let Some(endpoint) = self.endpoint.clone() else { return };
        if !approval.needs_retry() || approval.id.starts_with("issue:") || self.deciding.contains(&key)
            || !self.recovering.insert(key.clone())
        {
            return;
        }
        let generation = self.generation;
        let target = key.clone();
        let task = cx.background_executor().spawn(async move {
            HubClient::new(endpoint).dismiss_approval(&target.0, &target.1)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.recovering.remove(&key);
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        if approval.is_pending() && panel.find_approval(&key.0, &key.1).is_some() {
                            for project in panel.data.all_projects.iter_mut().chain(panel.data.project.iter_mut()) {
                                if project.id == key.0 {
                                    project.pending_approvals = project.pending_approvals.saturating_sub(1);
                                }
                            }
                        }
                        panel.remove_approval(&key.0, &key.1);
                        panel.feedback_success_detail("已忽略审批".into(), cx);
                        panel.start_fetch(cx);
                    }
                    Err(error) => panel.feedback_error(FeedbackSource::ApprovalRecovery, error.to_string()),
                }
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    fn apply_recovery_outcome(
        &mut self,
        project_id: &str,
        approval_id: &str,
        outcome: &ApprovalRecoveryOutcome,
    ) -> Approval {
        let mut approval =
            self.find_approval(project_id, approval_id).unwrap_or_else(|| Approval {
                id: approval_id.to_owned(),
                project_id: project_id.to_owned(),
                status: "blocked".to_owned(),
                ..Approval::default()
            });
        approval.apply_recovery(outcome);
        if approval.project_id.is_empty() {
            approval.project_id = project_id.to_owned();
        }
        if approval.id.is_empty() {
            approval.id = approval_id.to_owned();
        }
        self.store_approval(approval.clone());
        approval
    }

    fn find_approval(&self, project_id: &str, approval_id: &str) -> Option<Approval> {
        self.data
            .approvals
            .iter()
            .find(|approval| approval.project_id == project_id && approval.id == approval_id)
            .cloned()
            .or_else(|| {
                self.command_center
                    .as_ref()
                    .and_then(|center| center.find_approval(project_id, approval_id))
            })
    }

    fn store_approval(&mut self, approval: Approval) {
        let (project_id, approval_id) = (approval.project_id.clone(), approval.id.clone());
        if let Some(existing) = self
            .data
            .approvals
            .iter_mut()
            .find(|existing| existing.project_id == project_id && existing.id == approval_id)
        {
            *existing = approval.clone();
        } else if self.data.project.as_ref().is_some_and(|project| project.id == project_id) {
            self.data.approvals.push(approval.clone());
        }
        if let Some(center) = self.command_center.as_mut() {
            center.store_approval(approval);
        }
    }

    fn remove_approval(&mut self, project_id: &str, approval_id: &str) {
        self.data
            .approvals
            .retain(|approval| approval.project_id != project_id || approval.id != approval_id);
        if let Some(center) = self.command_center.as_mut() {
            center.remove_approval(project_id, approval_id);
        }
    }
}
