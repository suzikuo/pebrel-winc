//! Approval delivery/recovery wire types and the recovery-aware client calls.

use super::{
    Approval, ApprovalDecision, DECIDED_BY, HubClient, HubError, RECOVERY_DECIDED_BY,
    encode_path_segment,
};

impl HubClient {
    pub fn decide(
        &self,
        project_id: &str,
        approval_id: &str,
        decision: ApprovalDecision,
        reason: &str,
    ) -> Result<ApprovalDecisionOutcome, HubError> {
        let status = match decision {
            ApprovalDecision::Allow => "allowed",
            ApprovalDecision::Deny => "denied",
        };
        let payload = serde_json::json!({
            "status": status,
            "reason": reason,
            "decided_by": DECIDED_BY,
        });
        let body =
            serde_json::to_vec(&payload).map_err(|error| HubError::Decode(error.to_string()))?;
        let url = self.url(&format!(
            "/api/approvals/{}/{}/decide",
            encode_path_segment(project_id),
            encode_path_segment(approval_id)
        ));
        let response = self.execute_with_rejection("POST", &url, Some(&body))?;
        serde_json::from_slice(&response.body).map_err(|error| HubError::Decode(error.to_string()))
    }

    /// Retry delivering an already recorded approval decision through the ACP
    /// recovery endpoint, preserving workspace and task ownership.
    /// Archive an approval whose original delivery can no longer be used.
    pub fn dismiss_approval(&self, project: &str, approval: &str) -> Result<(), HubError> {
        let url = self.url(&format!(
            "/api/projects/{}/approvals/{}/dismiss",
            encode_path_segment(project), encode_path_segment(approval),
        ));
        self.execute_with_rejection("POST", &url, Some(b"{}"))?;
        Ok(())
    }

    pub fn recover_approval(
        &self,
        project_id: &str,
        approval_id: &str,
    ) -> Result<ApprovalRecoveryOutcome, HubError> {
        let payload = serde_json::json!({ "decided_by": RECOVERY_DECIDED_BY });
        let body =
            serde_json::to_vec(&payload).map_err(|error| HubError::Decode(error.to_string()))?;
        let url = self.url(&format!(
            "/api/approvals/{}/{}/recover",
            encode_path_segment(project_id),
            encode_path_segment(approval_id)
        ));
        let response = self.execute_with_rejection("POST", &url, Some(&body))?;
        serde_json::from_slice(&response.body).map_err(|error| HubError::Decode(error.to_string()))
    }

    /// Retry one member permission request (or a pending permission without an
    /// approval card) through the daemon's recovery endpoint.
    pub fn recover_member_permission(
        &self,
        project_id: &str,
        member_id: &str,
        permission_id: Option<&str>,
        approval_id: Option<&str>,
    ) -> Result<ApprovalRecoveryOutcome, HubError> {
        let mut payload = serde_json::Map::new();
        payload.insert("decided_by".to_owned(), serde_json::json!(RECOVERY_DECIDED_BY));
        if let Some(permission_id) = permission_id.filter(|value| !value.trim().is_empty()) {
            payload.insert("permission_id".to_owned(), serde_json::json!(permission_id));
        }
        if let Some(approval_id) = approval_id.filter(|value| !value.trim().is_empty()) {
            payload.insert("approval_id".to_owned(), serde_json::json!(approval_id));
        }
        let body = serde_json::to_vec(&serde_json::Value::Object(payload))
            .map_err(|error| HubError::Decode(error.to_string()))?;
        let url = self.url(&format!(
            "/api/projects/{}/members/{}/permissions/recover",
            encode_path_segment(project_id),
            encode_path_segment(member_id)
        ));
        let response = self.execute_with_rejection("POST", &url, Some(&body))?;
        serde_json::from_slice(&response.body).map_err(|error| HubError::Decode(error.to_string()))
    }
}

impl Approval {
    pub fn is_pending(&self) -> bool {
        self.status == "pending"
    }

    pub fn is_blocked_delivery(&self) -> bool {
        if let Some(delivery) = &self.delivery {
            return matches!(delivery.resolution(), Some(ApprovalRecoveryResolution::Blocked));
        }
        if let Some(issue) = &self.permission_issue {
            return issue.blocked || is_blocked_delivery_state(&issue.state);
        }
        !self.is_pending() && nonempty(&self.delivery_error).is_some()
    }

    pub fn is_recoverable(&self) -> bool {
        if self.is_pending() {
            return false;
        }
        self.is_blocked_delivery() || self.permission_issue.is_some()
    }

    pub fn is_actionable(&self) -> bool {
        self.is_pending() || self.is_recoverable()
    }

    pub fn needs_retry(&self) -> bool {
        self.is_recoverable() || self.is_blocked_delivery()
    }

    pub fn delivery_reason(&self) -> Option<String> {
        if let Some(delivery) = &self.delivery {
            if let Some(reason) = delivery.failure_reason() {
                return Some(reason);
            }
        }
        if let Some(issue) = &self.permission_issue {
            if let Some(reason) = issue.failure_reason() {
                return Some(reason);
            }
        }
        if let Some(reason) = nonempty(&self.delivery_error) {
            return Some(reason);
        }
        if self.permission_issue.is_some() {
            return nonempty(&self.summary_zh);
        }
        None
    }

    pub fn apply_recovery(&mut self, outcome: &ApprovalRecoveryOutcome) {
        if let Some(row) = &outcome.approval {
            let previous = self.clone();
            let mut merged = row.clone();
            if merged.project_id.is_empty() {
                merged.project_id = previous.project_id;
            }
            if merged.project_name.is_empty() {
                merged.project_name = previous.project_name;
            }
            if merged.member_id.is_none() {
                merged.member_id = previous.member_id;
            }
            if merged.pane_id.is_none() {
                merged.pane_id = previous.pane_id;
            }
            if merged.command.is_none() {
                merged.command = previous.command;
            }
            if merged.target_path.is_none() {
                merged.target_path = previous.target_path;
            }
            if merged.summary_zh.is_none() {
                merged.summary_zh = previous.summary_zh;
            }
            if merged.risk.is_empty() {
                merged.risk = previous.risk;
            }
            if merged.created_at.is_none() {
                merged.created_at = previous.created_at;
            }
            if merged.source.is_none() {
                merged.source = previous.source;
            }
            if merged.permission_issue.is_none() {
                merged.permission_issue = previous.permission_issue;
            }
            if merged.delivery.is_none() {
                merged.delivery = previous.delivery;
            }
            if merged.delivery_error.is_none() {
                merged.delivery_error = previous.delivery_error;
            }
            if merged.recovery_actions.is_empty() {
                merged.recovery_actions = previous.recovery_actions;
            }
            *self = merged;
        }
        let permission_id =
            self.permission_issue.as_ref().and_then(|issue| issue.permission_id.clone());
        if let Some(issue) = outcome.issue_for(permission_id.as_deref()) {
            if let Some(member_id) = nonempty(&issue.member_id) {
                self.member_id = Some(member_id);
            }
            if !issue.command.trim().is_empty() {
                self.command = Some(issue.command.clone());
            }
            self.permission_issue = Some(issue.clone());
            if let Some(delivery) = &issue.delivery {
                self.delivery = Some(delivery.clone());
            }
            if let Some(reason) = issue.failure_reason() {
                self.summary_zh = Some(reason);
            }
            self.delivery_error = nonempty(&issue.error)
                .or_else(|| nonempty(&issue.reason_zh))
                .or_else(|| self.delivery_error.clone());
            if !issue.recovery_actions.is_empty() {
                self.recovery_actions = issue.recovery_actions.clone();
            } else if !outcome.recovery_actions.is_empty() {
                self.recovery_actions = outcome.recovery_actions.clone();
            }
        } else if let Some(delivery) = &outcome.delivery {
            self.delivery = Some(delivery.clone());
            self.delivery_error = delivery.failure_reason();
            self.recovery_actions = if !outcome.recovery_actions.is_empty() {
                outcome.recovery_actions.clone()
            } else {
                delivery.recovery_actions.clone()
            };
        } else if outcome.error.is_some() || outcome.reason_zh.is_some() {
            self.delivery_error = outcome.error.clone().or_else(|| outcome.reason_zh.clone());
            let previous = self.delivery.clone().unwrap_or_default();
            self.delivery = Some(ApprovalDelivery {
                state: if previous.state.is_empty() {
                    "delivery_failed".to_owned()
                } else {
                    previous.state.clone()
                },
                reason_zh: outcome.reason_zh.clone().or_else(|| previous.reason_zh.clone()),
                error: outcome.error.clone().or_else(|| previous.error.clone()),
                last_error: previous.last_error.clone().or_else(|| outcome.error.clone()),
                recovery_actions: if outcome.recovery_actions.is_empty() {
                    previous.recovery_actions.clone()
                } else {
                    outcome.recovery_actions.clone()
                },
                ..previous
            });
            self.recovery_actions = outcome.recovery_actions.clone();
        }
        if let Some(delivery) = &self.delivery {
            self.delivered = delivery.delivered;
            if self.recovery_actions.is_empty() && !delivery.recovery_actions.is_empty() {
                self.recovery_actions = delivery.recovery_actions.clone();
            }
        }
        if matches!(
            outcome.resolution(),
            ApprovalRecoveryResolution::Delivered | ApprovalRecoveryResolution::Converged
        ) {
            self.recovery_actions.clear();
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct ApprovalRecoveryAction {
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub label_zh: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct ApprovalDelivery {
    pub state: String,
    pub bound: bool,
    pub delivered: bool,
    pub decision: Option<String>,
    pub status: Option<String>,
    pub attempts: u64,
    pub bind_attempts: u64,
    pub error: Option<String>,
    pub last_error: Option<String>,
    pub reason_zh: Option<String>,
    pub updated_at: Option<String>,
    pub recovery_actions: Vec<ApprovalRecoveryAction>,
}

impl ApprovalDelivery {
    pub fn failure_reason(&self) -> Option<String> {
        nonempty(&self.reason_zh)
            .or_else(|| nonempty(&self.error))
            .or_else(|| nonempty(&self.last_error))
    }

    pub fn resolution(&self) -> Option<ApprovalRecoveryResolution> {
        if self.delivered || self.state == "delivered" {
            return Some(ApprovalRecoveryResolution::Delivered);
        }
        match self.state.as_str() {
            "converged" | "dismissed" | "not_applicable" | "gone" => {
                Some(ApprovalRecoveryResolution::Converged)
            },
            "awaiting_decision" | "pending" => Some(ApprovalRecoveryResolution::AwaitingDecision),
            "evaluation_failed" | "bind_failed" | "delivery_failed" | "awaiting_binding"
            | "unmanaged" | "no_delivery_target" | "unavailable" => {
                Some(ApprovalRecoveryResolution::Blocked)
            },
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct PermissionIssue {
    pub member_id: Option<String>,
    pub session_id: Option<String>,
    pub permission_id: Option<String>,
    pub key: Option<String>,
    pub approval_id: Option<String>,
    pub approval_status: Option<String>,
    pub waiting_permission: bool,
    pub blocked: bool,
    pub state: String,
    pub error: Option<String>,
    pub reason: Option<String>,
    pub reason_zh: Option<String>,
    pub delivery: Option<ApprovalDelivery>,
    pub recovery_actions: Vec<ApprovalRecoveryAction>,
    pub tool_name: String,
    pub title: String,
    pub command: String,
    pub thread: String,
}

impl PermissionIssue {
    pub fn failure_reason(&self) -> Option<String> {
        self.delivery
            .as_ref()
            .and_then(ApprovalDelivery::failure_reason)
            .or_else(|| nonempty(&self.reason_zh))
            .or_else(|| nonempty(&self.error))
            .or_else(|| nonempty(&self.reason))
    }

    pub fn identifier(&self) -> String {
        if let Some(key) = nonempty(&self.key) {
            return format!("issue:{key}");
        }
        let member = self.member_id.as_deref().unwrap_or("member");
        let permission = self.permission_id.as_deref().unwrap_or("permission");
        format!("issue:{member}:{permission}")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct ApprovalDecisionOutcome {
    pub ok: bool,
    pub approval: Option<Approval>,
    pub delivered: bool,
    pub delivery: Option<ApprovalDelivery>,
    pub delivery_error: Option<String>,
    pub recovery_actions: Vec<ApprovalRecoveryAction>,
    pub retried: bool,
}

impl ApprovalDecisionOutcome {
    pub fn has_delivery_info(&self) -> bool {
        self.delivery.is_some()
            || nonempty(&self.delivery_error).is_some()
            || !self.recovery_actions.is_empty()
    }

    pub fn requires_recovery(&self) -> bool {
        if !self.has_delivery_info() {
            return false;
        }
        if let Some(delivery) = &self.delivery {
            if let Some(resolution) = delivery.resolution() {
                return matches!(resolution, ApprovalRecoveryResolution::Blocked);
            }
            return false;
        }
        nonempty(&self.delivery_error).is_some() || !self.recovery_actions.is_empty()
    }

    pub fn merged_approval(
        &self,
        fallback: Option<&Approval>,
        project_id: &str,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Approval {
        let fallback_approval = fallback.cloned();
        let returned = self.approval.clone().filter(|approval| !approval.id.is_empty());
        let mut merged = returned.or_else(|| fallback_approval.clone()).unwrap_or_default();
        if merged.id.is_empty() {
            merged.id = approval_id.to_owned();
        }
        if merged.project_id.is_empty() {
            merged.project_id = project_id.to_owned();
        }
        if let Some(fallback) = &fallback_approval {
            if merged.project_name.is_empty() {
                merged.project_name = fallback.project_name.clone();
            }
            if merged.member_id.is_none() {
                merged.member_id = fallback.member_id.clone();
            }
            if merged.pane_id.is_none() {
                merged.pane_id = fallback.pane_id;
            }
            if merged.command.is_none() {
                merged.command = fallback.command.clone();
            }
            if merged.target_path.is_none() {
                merged.target_path = fallback.target_path.clone();
            }
            if merged.summary_zh.is_none() {
                merged.summary_zh = fallback.summary_zh.clone();
            }
            if merged.risk.is_empty() {
                merged.risk = fallback.risk.clone();
            }
            if merged.created_at.is_none() {
                merged.created_at = fallback.created_at.clone();
            }
            if merged.source.is_none() {
                merged.source = fallback.source.clone();
            }
            if merged.permission_issue.is_none() {
                merged.permission_issue = fallback.permission_issue.clone();
            }
        }
        if merged.status.is_empty() || merged.status == "pending" {
            merged.status = match decision {
                ApprovalDecision::Allow => "allowed",
                ApprovalDecision::Deny => "denied",
            }
            .to_owned();
        }
        if self.has_delivery_info() {
            if let Some(delivery) = &self.delivery {
                merged.delivery = Some(delivery.clone());
            }
            merged.delivered = self.delivered;
            merged.delivery_error = nonempty(&self.delivery_error)
                .or_else(|| merged.delivery.as_ref().and_then(ApprovalDelivery::failure_reason));
            merged.recovery_actions = if !self.recovery_actions.is_empty() {
                self.recovery_actions.clone()
            } else {
                merged
                    .delivery
                    .as_ref()
                    .map(|delivery| delivery.recovery_actions.clone())
                    .unwrap_or_default()
            };
        }
        merged
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct ApprovalRecoveryOutcome {
    pub ok: bool,
    pub approval: Option<Approval>,
    pub recovered: bool,
    pub outcome: Option<String>,
    pub delivery: Option<ApprovalDelivery>,
    pub recovery_actions: Vec<ApprovalRecoveryAction>,
    pub workspace_preserved: bool,
    pub member_id: Option<String>,
    pub current_job_id: Option<String>,
    pub member_state: Option<String>,
    pub session_id: Option<String>,
    pub permissions: Vec<PermissionIssue>,
    pub issues: Vec<PermissionIssue>,
    pub reason_zh: Option<String>,
    pub error: Option<String>,
}

impl ApprovalRecoveryOutcome {
    pub fn issue_for(&self, permission_id: Option<&str>) -> Option<&PermissionIssue> {
        let matches = |issue: &PermissionIssue| match permission_id.map(str::trim) {
            Some(expected) if !expected.is_empty() => {
                issue.permission_id.as_deref() == Some(expected)
            },
            _ => true,
        };
        let matching = self
            .permissions
            .iter()
            .find(|issue| matches(issue))
            .or_else(|| self.issues.iter().find(|issue| matches(issue)));
        if permission_id.map(str::trim).is_some_and(|expected| !expected.is_empty()) {
            return matching;
        }
        matching.or_else(|| self.permissions.first()).or_else(|| self.issues.first())
    }

    pub fn resolution(&self) -> ApprovalRecoveryResolution {
        if !self.ok {
            return ApprovalRecoveryResolution::Blocked;
        }
        if let Some(delivery) = &self.delivery {
            if let Some(resolution) = delivery.resolution() {
                return resolution;
            }
        }
        if let Some(outcome) = nonempty(&self.outcome) {
            match outcome.as_str() {
                "delivered" => return ApprovalRecoveryResolution::Delivered,
                "converged" | "dismissed" | "not_applicable" | "gone" => {
                    return ApprovalRecoveryResolution::Converged
                },
                "awaiting_decision" | "pending" => {
                    return ApprovalRecoveryResolution::AwaitingDecision
                },
                "unavailable" | "blocked" => return ApprovalRecoveryResolution::Blocked,
                _ => {},
            }
        }
        let candidates: Vec<&PermissionIssue> =
            self.permissions.iter().chain(self.issues.iter()).collect();
        if !candidates.is_empty() {
            if candidates.iter().any(|issue| {
                issue.blocked
                    || is_blocked_delivery_state(&issue.state)
                    || matches!(
                        issue.delivery.as_ref().and_then(ApprovalDelivery::resolution),
                        Some(ApprovalRecoveryResolution::Blocked)
                    )
            }) {
                return ApprovalRecoveryResolution::Blocked;
            }
            if candidates.iter().any(|issue| {
                issue.state == "delivered"
                    || matches!(
                        issue.delivery.as_ref().and_then(ApprovalDelivery::resolution),
                        Some(ApprovalRecoveryResolution::Delivered)
                    )
            }) {
                return ApprovalRecoveryResolution::Delivered;
            }
            if candidates.iter().any(|issue| {
                issue.state == "awaiting_decision"
                    || matches!(
                        issue.delivery.as_ref().and_then(ApprovalDelivery::resolution),
                        Some(ApprovalRecoveryResolution::AwaitingDecision)
                    )
            }) {
                return ApprovalRecoveryResolution::AwaitingDecision;
            }
            if candidates.iter().any(|issue| {
                matches!(issue.state.as_str(), "converged" | "dismissed" | "not_applicable")
                    || matches!(
                        issue.delivery.as_ref().and_then(ApprovalDelivery::resolution),
                        Some(ApprovalRecoveryResolution::Converged)
                    )
            }) {
                return ApprovalRecoveryResolution::Converged;
            }
            return ApprovalRecoveryResolution::Blocked;
        }
        if let Some(delivery) = &self.delivery {
            if let Some(resolution) = delivery.resolution() {
                return resolution;
            }
            return ApprovalRecoveryResolution::Blocked;
        }
        if self.recovered {
            return ApprovalRecoveryResolution::Delivered;
        }
        ApprovalRecoveryResolution::Converged
    }

    pub fn error_message(&self) -> Option<String> {
        nonempty(&self.error)
            .or_else(|| self.delivery.as_ref().and_then(ApprovalDelivery::failure_reason))
            .or_else(|| {
                self.issues
                    .iter()
                    .chain(self.permissions.iter())
                    .find_map(PermissionIssue::failure_reason)
            })
            .or_else(|| nonempty(&self.reason_zh))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalRecoveryResolution {
    Delivered,
    Converged,
    AwaitingDecision,
    Blocked,
}

fn nonempty(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn is_blocked_delivery_state(state: &str) -> bool {
    matches!(
        state,
        "evaluation_failed" | "bind_failed" | "delivery_failed" | "awaiting_binding" | "unmanaged"
            | "no_delivery_target"
    )
}
