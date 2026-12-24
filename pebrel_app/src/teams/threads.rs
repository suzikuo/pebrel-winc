//! Discussion threads, protocol state projections and human override decisions.

use std::collections::BTreeMap;

use super::{HubClient, HubError, Member, Message, encode_path_segment};

/// One collaboration thread (`GET /threads` or `snapshot.threads`).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct ThreadInfo {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub created_by: String,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub last_message_preview: Option<String>,
    #[serde(default)]
    pub cleared_rowid: u64,
    #[serde(default)]
    pub last_activity_at: Option<String>,
    #[serde(default)]
    pub unread_count: u64,
    /// First message newer than this member's read cursor (same channel).
    #[serde(default)]
    pub first_unread_id: Option<String>,
    #[serde(default)]
    pub first_unread_rowid: Option<u64>,
    #[serde(default)]
    pub default_target_id: Option<String>,
    #[serde(default)]
    pub pinned_target_id: Option<String>,
    #[serde(default)]
    pub members: Vec<String>,
}

/// Protocol state projection returned by `/snapshot` (`protocols[]`),
/// `GET /threads/:id/protocol` and `POST /threads/:id/human_override`.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct ThreadProtocol {
    #[serde(default)]
    pub thread_id: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub protocol: String,
    #[serde(default)]
    pub participants: BTreeMap<String, String>,
    #[serde(default)]
    pub moderator: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub terminals: Vec<String>,
    #[serde(default)]
    pub current: ProtocolCurrentState,
    #[serde(default)]
    pub obligations: Vec<ProtocolObligation>,
}

impl ThreadProtocol {
    /// True once the protocol has reached one of its declared terminal states.
    pub fn is_terminal(&self) -> bool {
        self.current.terminal || self.terminals.iter().any(|terminal| terminal == &self.state)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct ProtocolCurrentState {
    #[serde(default)]
    pub terminal: bool,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub executor: Option<String>,
    #[serde(default)]
    pub owners: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct ProtocolObligation {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub member_id: String,
    #[serde(default)]
    pub state: String,
}

/// One source message's joint review record (`joint_reviews[]` in `/snapshot`).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct JointReview {
    #[serde(default)]
    pub message_id: String,
    #[serde(default)]
    pub thread_id: String,
    #[serde(default)]
    pub owner_id: String,
    #[serde(default)]
    pub reviewers: Vec<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub approvals: BTreeMap<String, String>,
    #[serde(default)]
    pub dissent: Vec<String>,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub job_id: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub required: Vec<String>,
    #[serde(default)]
    pub waiting_on: Vec<String>,
}

/// Existing group protocols still require role mapping during roster edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadPreset {
    PairChat,
    ReviewPair,
    Brainstorm,
}

impl ThreadPreset {
    pub fn min_participants(self) -> usize {
        match self {
            Self::PairChat | Self::ReviewPair => 2,
            Self::Brainstorm => 1,
        }
    }
}

/// Request payload to create a new protocol discussion group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateThreadRequest {
    pub title: String,
    pub participant_ids: Vec<String>,
}

/// Result returned after creating a discussion group.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CreateThreadOutcome {
    pub thread: ThreadInfo,
    pub protocol: Option<ThreadProtocol>,
}

/// One revision-checked human override for decisions and roster edits.
#[derive(Clone, Debug)]
pub enum ThreadChange {
    Decision { state: String, note: Option<String> },
    Invite { members: Vec<String>, remove: Vec<String> },
    Members { participants: BTreeMap<String, String>, moderator: Option<String> },
}

/// Outcome of updating a member's model either live or in `team.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberModelUpdateOutcome {
    HotSwitched,
    SavedNextStart,
}

/// Build a deterministic ASCII thread id from a user-entered title and clock.
pub fn build_thread_id(title: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in title.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            if slug.is_empty() && lower.is_ascii_digit() {
                slug.push_str("t-");
            }
            slug.push(lower);
            prev_dash = false;
        } else if !slug.is_empty() && !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 24 {
            break;
        }
    }
    let slug = slug.trim_matches('-');
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() % 1_000_000)
        .unwrap_or(1);
    if slug.is_empty() {
        format!("chat-{suffix}")
    } else {
        format!("{slug}-{suffix}")
    }
}

/// Map selected roster members to the backend protocol's required role names
/// so `POST /threads` never triggers `protocol_owner_missing`.
pub fn build_protocol_participants(
    preset: ThreadPreset,
    participant_ids: &[String],
    roster: &[Member],
) -> Result<(BTreeMap<String, String>, Option<String>), HubError> {
    let mut unique: Vec<String> = Vec::new();
    for id in participant_ids {
        let trimmed = id.trim();
        if !trimmed.is_empty() && !unique.iter().any(|existing| existing == trimmed) {
            unique.push(trimmed.to_owned());
        }
    }
    if unique.len() < preset.min_participants() {
        return Err(HubError::Rejected {
            status: 400,
            message: if preset.min_participants() >= 2 {
                "at least two participants are required".to_owned()
            } else {
                "at least one participant is required".to_owned()
            },
        });
    }

    let mut roles = BTreeMap::new();
    match preset {
        ThreadPreset::PairChat => {
            for (index, id) in unique.iter().enumerate() {
                roles.insert(id.clone(), if index == 0 { "first" } else { "second" }.to_owned());
            }
            Ok((roles, None))
        }
        ThreadPreset::ReviewPair => {
            let is_reviewer = |id: &str| {
                let lower = id.to_ascii_lowercase();
                if matches!(lower.as_str(), "pm" | "qa" | "lead" | "review" | "reviewer") {
                    return true;
                }
                roster.iter().find(|member| member.id == id).is_some_and(|member| {
                    let role = member.role.to_ascii_lowercase();
                    member.is_coordinator
                        || role.contains("review")
                        || role.contains("主管")
                        || role.contains("测试")
                        || role.contains("产品")
                })
            };
            let mut reviewer_count = 0usize;
            let mut impl_count = 0usize;
            for id in &unique {
                if is_reviewer(id) {
                    roles.insert(id.clone(), "review".to_owned());
                    reviewer_count += 1;
                } else {
                    roles.insert(id.clone(), "impl".to_owned());
                    impl_count += 1;
                }
            }
            if reviewer_count == 0 {
                if let Some(last) = unique.last() {
                    roles.insert(last.clone(), "review".to_owned());
                }
            } else if impl_count == 0 {
                if let Some(first) = unique.first() {
                    roles.insert(first.clone(), "impl".to_owned());
                }
            }
            Ok((roles, None))
        }
        ThreadPreset::Brainstorm => {
            for id in &unique {
                roles.insert(id.clone(), "participant".to_owned());
            }
            let moderator = unique
                .iter()
                .find(|id| {
                    roster
                        .iter()
                        .find(|member| &member.id == *id)
                        .is_some_and(|member| member.is_coordinator)
                })
                .cloned()
                .or_else(|| unique.first().cloned());
            Ok((roles, moderator))
        }
    }
}

#[derive(serde::Deserialize)]
struct ThreadsResponse {
    #[serde(default)]
    threads: Vec<ThreadInfo>,
}

#[derive(serde::Deserialize)]
struct ThreadMessagesResponse {
    #[serde(default)]
    messages: Vec<Message>,
}

/// Stored read position returned by `POST /threads/:id/read`.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct ThreadReadCursor {
    #[serde(default)]
    pub thread_id: String,
    #[serde(default)]
    pub member_id: String,
    #[serde(default)]
    pub last_rowid: u64,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub unread_count: u64,
}

#[derive(serde::Deserialize)]
struct ThreadReadResponse {
    #[serde(default)]
    ok: bool,
    cursor: ThreadReadCursor,
}

#[derive(serde::Deserialize)]
struct ThreadProtocolResponse {
    protocol: ThreadProtocol,
}

#[derive(serde::Deserialize)]
struct CreateThreadResponse {
    #[serde(default)]
    thread: Option<ThreadInfo>,
    #[serde(default)]
    protocol: Option<ThreadProtocol>,
}

#[derive(Default, Debug, serde::Serialize)]
pub struct ThreadPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Omit unchanged pins, send null to resume automatic routing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned_target_id: Option<Option<String>>,
}

impl HubClient {
    pub fn patch_thread(
        &self,
        project: &str,
        thread: &str,
        patch: &ThreadPatch,
    ) -> Result<ThreadInfo, HubError> {
        #[derive(serde::Deserialize)]
        struct Response {
            ok: bool,
            thread: ThreadInfo,
        }
        let url = self.url(&format!(
            "/api/projects/{}/threads/{}",
            encode_path_segment(project), encode_path_segment(thread)
        ));
        let body = serde_json::to_vec(patch).map_err(|e| HubError::Decode(e.to_string()))?;
        let response = self.execute_with_rejection("PATCH", &url, Some(&body))?;
        let result: Response = serde_json::from_slice(&response.body)
            .map_err(|e| HubError::Decode(e.to_string()))?;
        if !result.ok || result.thread.id != thread {
            return Err(HubError::Decode("群设置更新结果异常".into()));
        }
        Ok(result.thread)
    }

    pub fn list_threads(&self, project_id: &str) -> Result<Vec<ThreadInfo>, HubError> {
        let response: ThreadsResponse = self.get_json(&format!(
            "/api/projects/{}/threads",
            encode_path_segment(project_id)
        ))?;
        Ok(response.threads)
    }

    pub fn list_thread_messages(
        &self,
        project_id: &str,
        thread_id: &str,
    ) -> Result<Vec<Message>, HubError> {
        let response: ThreadMessagesResponse = self.get_json(&format!(
            "/api/projects/{}/threads/{}/messages",
            encode_path_segment(project_id),
            encode_path_segment(thread_id)
        ))?;
        Ok(response.messages)
    }

    pub fn list_thread_messages_around(
        &self,
        project_id: &str,
        thread_id: &str,
        around_rowid: u64,
    ) -> Result<Vec<Message>, HubError> {
        let response: ThreadMessagesResponse = self.get_json(&format!(
            "/api/projects/{}/threads/{}/messages?around_rowid={}",
            encode_path_segment(project_id),
            encode_path_segment(thread_id),
            around_rowid
        ))?;
        Ok(response.messages)
    }

    /// Advance the personal read cursor for one channel (`POST /threads/:id/read`).
    /// `upto_rowid` is the rendered tail's server `seq`; the hub verifies it
    /// belongs to the channel and never advances past it. The returned cursor
    /// carries the recomputed unread count.
    pub fn mark_thread_read(
        &self,
        project_id: &str,
        thread_id: &str,
        member_id: &str,
        upto_rowid: u64,
    ) -> Result<ThreadReadCursor, HubError> {
        let member_id = member_id.trim();
        if project_id.trim().is_empty()
            || thread_id.trim().is_empty()
            || member_id.is_empty()
            || upto_rowid == 0
        {
            return Err(HubError::Rejected {
                status: 400,
                message: "project, thread, member and rendered tail are required".to_owned(),
            });
        }
        let url = self.url(&format!(
            "/api/projects/{}/threads/{}/read",
            encode_path_segment(project_id),
            encode_path_segment(thread_id)
        ));
        let body = serde_json::to_vec(&serde_json::json!({
            "member_id": member_id,
            "upto_rowid": upto_rowid,
        }))
        .map_err(|error| HubError::Decode(error.to_string()))?;
        let response = self.execute_with_rejection("POST", &url, Some(&body))?;
        let parsed: ThreadReadResponse = serde_json::from_slice(&response.body)
            .map_err(|error| HubError::Decode(error.to_string()))?;
        if !parsed.ok || parsed.cursor.thread_id != thread_id {
            return Err(HubError::Decode("已读位置更新结果异常".into()));
        }
        Ok(parsed.cursor)
    }

    pub fn thread_protocol(
        &self,
        project_id: &str,
        thread_id: &str,
    ) -> Result<ThreadProtocol, HubError> {
        let response: ThreadProtocolResponse = self.get_json(&format!(
            "/api/projects/{}/threads/{}/protocol",
            encode_path_segment(project_id),
            encode_path_segment(thread_id)
        ))?;
        Ok(response.protocol)
    }

    pub fn create_thread(
        &self,
        project_id: &str,
        request: &CreateThreadRequest,
        roster: &[Member],
    ) -> Result<CreateThreadOutcome, HubError> {
        let title = request.title.trim();
        if title.is_empty() {
            return Err(HubError::Rejected {
                status: 400,
                message: "thread title is required".to_owned(),
            });
        }
        let members = &request.participant_ids;
        if members.is_empty() || members.iter().any(|id| !roster.iter().any(|m| &m.id == id && !m.is_approver)) {
            return Err(HubError::Rejected { status: 400, message: "请选择有效成员".into() });
        }
        let id = build_thread_id(title);
        let payload = serde_json::json!({"id": id, "title": title, "members": members, "auto_start": true});
        let body =
            serde_json::to_vec(&payload).map_err(|error| HubError::Decode(error.to_string()))?;
        let url = self.url(&format!("/api/projects/{}/threads", encode_path_segment(project_id)));
        let response = self.execute_with_rejection("POST", &url, Some(&body))?;
        let parsed: CreateThreadResponse = serde_json::from_slice(&response.body)
            .map_err(|error| HubError::Decode(error.to_string()))?;
        let thread = parsed.thread.unwrap_or(ThreadInfo {
            id,
            title: title.to_owned(),
            kind: "protocol".to_owned(),
            ..ThreadInfo::default()
        });
        Ok(CreateThreadOutcome { thread, protocol: parsed.protocol })
    }

    pub fn send_thread_message(
        &self,
        project_id: &str,
        thread_id: &str,
        to_id: &str,
        body: &str,
        kind: &str,
        reply_to: Option<&str>,
        attachments: &[String],
    ) -> Result<Option<Message>, HubError> {
        self.send_thread_message_with_options(
            project_id,
            thread_id,
            to_id,
            body.trim(),
            kind,
            reply_to,
            attachments,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn send_thread_message_with_options(
        &self,
        project_id: &str,
        thread_id: &str,
        to_id: &str,
        body: &str,
        kind: &str,
        reply_to: Option<&str>,
        attachments: &[String],
        joint: bool,
    ) -> Result<Option<Message>, HubError> {
        let thread_id = thread_id.trim();
        let thread_id = if thread_id.is_empty() { "general" } else { thread_id };
        let to_id = to_id.trim();
        // The Teams composer scans this same body. Leading whitespace can
        // make the first line code, so only trim when checking emptiness.
        if to_id.is_empty() || body.trim().is_empty() {
            return Err(HubError::Rejected {
                status: 400,
                message: "recipient and message body are required".to_owned(),
            });
        }
        let mut payload = serde_json::json!({
            "thread_id": thread_id,
            "from_id": "human",
            "to_id": to_id,
            "kind": kind,
            "body": body,
        });
        if !attachments.is_empty() {
            payload["attachments"] = serde_json::json!(attachments);
        }
        if let Some(id) = reply_to {
            payload["reply_to"] = id.into();
        }
        if joint {
            payload["joint"] = true.into();
        }
        let body =
            serde_json::to_vec(&payload).map_err(|error| HubError::Decode(error.to_string()))?;
        let url = self.url(&format!("/api/projects/{}/messages", encode_path_segment(project_id)));
        let response = self.execute_with_rejection("POST", &url, Some(&body))?;
        #[derive(serde::Deserialize)]
        struct Created {
            #[serde(default)]
            message: Option<Message>,
        }
        Ok(serde_json::from_slice::<Created>(&response.body)
            .map_err(|error| HubError::Decode(error.to_string()))?
            .message)
    }

    /// Recall one own chat message (`POST /messages/:id/revoke`). The daemon
    /// withdraws still-queued recipients and interrupts only the active turn
    /// bound to this message; repeating the call returns the recorded outcome.
    pub fn revoke_message(&self, project_id: &str, message_id: &str) -> Result<Message, HubError> {
        let url = self.url(&format!(
            "/api/projects/{}/messages/{}/revoke",
            encode_path_segment(project_id),
            encode_path_segment(message_id)
        ));
        let body = serde_json::to_vec(&serde_json::json!({ "actor_id": "human" }))
            .map_err(|error| HubError::Decode(error.to_string()))?;
        let response = self.execute_with_rejection("POST", &url, Some(&body))?;
        #[derive(serde::Deserialize)]
        struct Revoked {
            message: Message,
        }
        let revoked: Revoked = serde_json::from_slice(&response.body)
            .map_err(|error| HubError::Decode(error.to_string()))?;
        Ok(revoked.message)
    }

    /// Finalize/override a protocol discussion via `POST /threads/:tid/human_override`.
    /// When `note` is provided, posts a decision record to the thread after the
    /// protocol state transition succeeds.
    pub fn human_override_thread(
        &self,
        project_id: &str,
        thread_id: &str,
        revision: u64,
        change: &ThreadChange,
    ) -> Result<ThreadProtocol, HubError> {
        if let ThreadChange::Invite { members, remove } = change {
            if thread_id.is_empty() || thread_id == "general" || members.is_empty() {
                return Err(HubError::Rejected { status: 400, message: "无效的群聊邀请".into() });
            }
            let url = self.url(&format!("/api/projects/{}/threads/{}/members", encode_path_segment(project_id), encode_path_segment(thread_id)));
            let payload = serde_json::json!({"members": members, "revision": revision, "auto_start": true}).to_string();
            let response = self.execute_with_rejection("POST", &url, Some(payload.as_bytes()))?;
            let mut updated: ThreadProtocolResponse = serde_json::from_slice(&response.body).map_err(|error| HubError::Decode(error.to_string()))?;
            if remove.is_empty() { return Ok(updated.protocol); }
            // A mixed roster edit must use the revision returned by the invite.
            updated.protocol.participants.retain(|id, _| !remove.contains(id));
            let moderator = updated.protocol.moderator.filter(|id| !remove.contains(id));
            return self.human_override_thread(project_id, thread_id, updated.protocol.revision, &ThreadChange::Members { participants: updated.protocol.participants, moderator });
        }
        let (payload, note) = match change {
            ThreadChange::Decision { state, note } if !state.trim().is_empty() => (
                serde_json::json!({ "revision": revision, "state": state.trim() }), note.as_deref(),
            ),
            ThreadChange::Members { participants, moderator } if !participants.is_empty() => (
                serde_json::json!({ "revision": revision, "participants": participants, "moderator": moderator }), None,
            ),
            _ => return Err(HubError::Rejected { status: 400, message: "invalid thread change".into() }),
        };
        if thread_id.trim().is_empty() || thread_id == "general" {
            return Err(HubError::Rejected {
                status: 400,
                message: "a discussion group is required".to_owned(),
            });
        }
        let body =
            serde_json::to_vec(&payload).map_err(|error| HubError::Decode(error.to_string()))?;
        let url = self.url(&format!(
            "/api/projects/{}/threads/{}/human_override",
            encode_path_segment(project_id),
            encode_path_segment(thread_id)
        ));
        let response = self.execute_with_rejection("POST", &url, Some(&body))?;
        let parsed: ThreadProtocolResponse = serde_json::from_slice(&response.body)
            .map_err(|error| HubError::Decode(error.to_string()))?;
        if let Some(note) = note.map(str::trim).filter(|text| !text.is_empty()) {
            let _ = self.send_thread_message(project_id, thread_id, "all", note, "decision", None, &[]);
        }
        Ok(parsed.protocol)
    }

    /// Hot-switch a running non-protected worker's model via
    /// `POST /api/projects/:id/members/:member/switch-agent`.
    pub fn switch_member_model(
        &self,
        project_id: &str,
        member_id: &str,
        cli: &str,
        model: &str,
    ) -> Result<(), HubError> {
        self.switch_agent(project_id, member_id, cli, model, None)
    }

    pub fn switch_agent(
        &self,
        project_id: &str,
        member_id: &str,
        cli: &str,
        model: &str,
        channel: Option<&str>,
    ) -> Result<(), HubError> {
        let model = model.trim();
        if model.is_empty() {
            return Err(HubError::Rejected {
                status: 400,
                message: "model is required".to_owned(),
            });
        }
        let mut payload = serde_json::json!({ "model": model });
        let cli = cli.trim();
        if !cli.is_empty() {
            payload["cli"] = serde_json::json!(cli);
        }
        if let Some(channel) = channel {
            payload["channel"] = serde_json::json!(channel);
        }
        let body =
            serde_json::to_vec(&payload).map_err(|error| HubError::Decode(error.to_string()))?;
        let url = self.url(&format!(
            "/api/projects/{}/members/{}/switch-agent",
            encode_path_segment(project_id),
            encode_path_segment(member_id)
        ));
        self.execute_with_rejection("POST", &url, Some(&body))?;
        Ok(())
    }

    /// Save the member's CLI and model for the next launch via `GET/PUT /team`.
    pub fn update_member_model_roster(
        &self,
        project_id: &str,
        member_id: &str,
        cli: &str,
        model: &str,
    ) -> Result<MemberModelUpdateOutcome, HubError> {
        let model = model.trim();
        if model.is_empty() {
            return Err(HubError::Rejected {
                status: 400,
                message: "model is required".to_owned(),
            });
        }
        #[derive(serde::Deserialize)]
        struct TeamResponse {
            #[serde(default)]
            team: Option<serde_json::Value>,
        }
        #[derive(serde::Deserialize)]
        struct PutTeamResponse {
            #[serde(default)]
            applied_to_daemon: bool,
        }
        let team_path = format!("/api/projects/{}/team", encode_path_segment(project_id));
        let response: TeamResponse = self.get_json(&team_path)?;
        let mut team = response.team.filter(serde_json::Value::is_object).ok_or_else(|| {
            HubError::Rejected { status: 404, message: "team not found".to_owned() }
        })?;
        let members = team
            .get_mut("members")
            .and_then(serde_json::Value::as_array_mut)
            .ok_or_else(|| HubError::Rejected {
                status: 400,
                message: "team roster is not editable".to_owned(),
            })?;
        let Some(entry) = members
            .iter_mut()
            .find(|entry| entry.get("id").and_then(serde_json::Value::as_str) == Some(member_id))
        else {
            return Err(HubError::Rejected {
                status: 404,
                message: "member not found".to_owned(),
            });
        };
        if let Some(object) = entry.as_object_mut() {
            let cli = cli.trim();
            if !cli.is_empty() && object.get("cli").and_then(serde_json::Value::as_str) != Some(cli) {
                object.insert("cli".to_owned(), serde_json::json!(cli));
                // Let the new CLI select its own transport and reasoning defaults.
                for key in ["channel", "rpc", "effort"] {
                    object.remove(key);
                }
            }
            object.insert("model".to_owned(), serde_json::json!(model));
        }
        let body = serde_json::to_vec(&serde_json::json!({ "team": team }))
            .map_err(|error| HubError::Decode(error.to_string()))?;
        let url = self.url(&team_path);
        let put_response = self.execute_with_rejection("PUT", &url, Some(&body))?;
        let parsed: PutTeamResponse =
            serde_json::from_slice(&put_response.body).unwrap_or(PutTeamResponse {
                applied_to_daemon: false,
            });
        Ok(if parsed.applied_to_daemon {
            MemberModelUpdateOutcome::HotSwitched
        } else {
            MemberModelUpdateOutcome::SavedNextStart
        })
    }
}
