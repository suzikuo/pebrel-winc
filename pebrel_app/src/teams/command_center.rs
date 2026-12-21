use super::{HubClient, HubError, encode_path_segment};

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct JobCounts {
    pub running: u32,
    pub queued: u32,
    pub assigned: u32,
    pub todo: u32,
    pub review: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct RunningJob {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct InboxMessage {
    pub id: String,
    pub project_id: String,
    pub project_name: String,
    /// Channel the reminder was sent in; older hubs omit it (empty).
    #[serde(default)]
    pub thread_id: String,
    pub from_id: String,
    pub created_at: String,
    pub body: String,
    pub unread: bool,
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
pub struct InboxPage {
    pub messages: Vec<InboxMessage>,
    pub next_cursor: Option<String>,
    pub unavailable_projects: Vec<String>,
}

impl HubClient {
    pub fn inbox(
        &self,
        online: bool,
        group: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<InboxPage, HubError> {
        let mut route = format!("/api/inbox?online={}", u8::from(online));
        if let Some(group) = group {
            route.push_str(&format!("&group={}", encode_path_segment(group)));
        }
        if let Some(cursor) = cursor {
            route.push_str(&format!("&cursor={}", encode_path_segment(cursor)));
        }
        self.get_json(&route)
    }

    pub fn ack_inbox(&self, message: &InboxMessage) -> Result<(), HubError> {
        let route = format!(
            "/api/projects/{}/messages/{}/ack",
            encode_path_segment(&message.project_id),
            encode_path_segment(&message.id),
        );
        self.execute("POST", &self.url(&route), Some(br#"{"actor_id":"lead"}"#))?;
        Ok(())
    }

    pub fn reply_inbox(&self, message: &InboxMessage, text: &str) -> Result<(), HubError> {
        let body = serde_json::to_vec(&serde_json::json!({
            "project_id": message.project_id,
            "message_id": message.id,
            "body": text,
        }))
        .map_err(|error| HubError::Decode(error.to_string()))?;
        self.execute("POST", &self.url("/api/inbox/reply"), Some(&body))?;
        Ok(())
    }
}
