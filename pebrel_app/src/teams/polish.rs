use super::{HubClient, HubError, encode_path_segment};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct HeldSummary {
    pub total: u64,
    pub members: Vec<HeldMember>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct HeldMember {
    pub member_id: String,
    pub held_total: u64,
    pub batch_version: u64,
}

#[derive(Debug, Deserialize)]
pub struct PendingPage {
    pub member_id: String,
    pub batch_version: u64,
    pub held_total: u64,
    pub messages: Vec<PendingMessage>,
    pub page: PendingPagination,
    pub obligations: Vec<PendingObligation>,
    pub current_turn: Option<PendingTurn>,
}

#[derive(Debug, Deserialize)]
pub struct PendingPagination {
    pub next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PendingMessage {
    pub id: String,
    pub from_id: String,
    pub thread_id: String,
    pub thread_title: Option<String>,
    pub summary: String,
    pub body: String,
    pub status: String,
    pub held: bool,
}

#[derive(Debug, Deserialize)]
pub struct PendingObligation {
    pub kind: String,
    pub subject_id: String,
    pub actions: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct PendingTurn {
    pub turn_epoch: u64,
    pub thread_id: String,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PendingAction {
    Resume,
    Skip,
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum PendingTarget {
    Item { batch_version: u64, item_ids: [String; 1] },
    Batch { batch_version: u64 },
}

#[derive(Debug, Deserialize)]
pub struct PendingResolution {
    pub member_id: String,
    pub batch_version: u64,
    pub held_total: u64,
    pub processed: u64,
    pub changed: Vec<PendingChange>,
}

#[derive(Debug, Deserialize)]
pub struct PendingChange {
    pub message_id: String,
    pub status: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct ApproverModel {
    #[serde(default)]
    pub configured_model: Option<String>,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub http_enabled: Option<bool>,
    #[serde(default)]
    pub effective_model: Option<String>,
    #[serde(default)]
    pub editable: bool,
    #[serde(default)]
    pub apply_timing: String,
    #[serde(default)]
    pub env_override: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct NextStartAgent {
    pub cli: String,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub effort: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct NextStartResult {
    pub pending_next_start: Option<NextStartAgent>,
    pub current_live: LiveAgent,
}

#[derive(Debug, Deserialize)]
pub struct LiveAgent {
    pub cli: String,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub effort: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ClearThread {
    pub thread_id: String,
    pub cleared_rowid: u64,
    pub read_cursor_rowid: u64,
    pub unread_count: u64,
}

impl ApproverModel {
    /// A projection that explicitly reports HTTP approval disabled still runs the
    /// built-in rule approver; legacy projections without the flag keep their
    /// previous effective-model display for deserialization compatibility.
    pub fn rules_only(&self) -> bool {
        self.http_enabled == Some(false)
    }

    pub fn effective_runtime_model(&self) -> Option<&str> {
        if self.rules_only() {
            return None;
        }
        self.effective_model.as_deref().filter(|model| !model.trim().is_empty())
    }

    pub fn configured_value(&self) -> &str {
        self.configured_model
            .as_deref()
            .or_else(|| self.http_enabled.is_none().then_some(self.effective_model.as_deref()).flatten())
            .unwrap_or("")
    }

    pub fn has_configured_model(&self) -> bool {
        self.configured_model.as_deref().is_some_and(|model| !model.trim().is_empty())
    }
}

impl HubClient {
    pub fn pending_messages(
        &self,
        project: &str,
        member: &str,
        cursor: Option<&str>,
    ) -> Result<PendingPage, HubError> {
        let mut path = format!(
            "/api/projects/{}/messages/pending?member_id={}",
            encode_path_segment(project),
            encode_path_segment(member),
        );
        if let Some(cursor) = cursor {
            path.push_str("&cursor=");
            path.push_str(&encode_path_segment(cursor));
        }
        self.get_json(&path)
    }

    pub fn resolve_pending(
        &self,
        project: &str,
        member: &str,
        action: PendingAction,
        target: PendingTarget,
    ) -> Result<PendingResolution, HubError> {
        #[derive(Serialize)]
        struct Request<'a> {
            member_id: &'a str,
            action: PendingAction,
            #[serde(flatten)]
            target: PendingTarget,
        }
        self.post_polish(
            &format!("/api/projects/{}/messages/pending/resolve", encode_path_segment(project)),
            &Request { member_id: member, action, target },
        )
    }

    pub fn stage_next_start_agent(
        &self,
        project: &str,
        member: &str,
        cli: &str,
        model: &str,
    ) -> Result<NextStartResult, HubError> {
        self.post_polish(
            &format!(
                "/api/projects/{}/members/{}/next-start-agent",
                encode_path_segment(project),
                encode_path_segment(member),
            ),
            &serde_json::json!({ "cli": cli, "model": model }),
        )
    }

    pub fn stage_next_start_member_settings(
        &self,
        project: &str,
        member: &str,
        update: &super::MemberSettingsUpdate,
    ) -> Result<NextStartResult, HubError> {
        self.post_polish(
            &format!(
                "/api/projects/{}/members/{}/next-start-agent",
                encode_path_segment(project), encode_path_segment(member),
            ),
            update,
        )
    }

    pub fn clear_thread(
        &self,
        project: &str,
        thread: &str,
        tail_rowid: u64,
    ) -> Result<ClearThread, HubError> {
        self.post_polish(
            &format!(
                "/api/projects/{}/threads/{}/clear",
                encode_path_segment(project),
                encode_path_segment(thread),
            ),
            &serde_json::json!({ "tail_rowid": tail_rowid }),
        )
    }

    fn post_polish<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        request: &impl Serialize,
    ) -> Result<T, HubError> {
        let body =
            serde_json::to_vec(request).map_err(|error| HubError::Decode(error.to_string()))?;
        let response = self.execute_with_rejection("POST", &self.url(path), Some(&body))?;
        serde_json::from_slice(&response.body).map_err(|error| HubError::Decode(error.to_string()))
    }
}
