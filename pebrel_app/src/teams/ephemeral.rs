use super::{HubClient, HubError, ProjectSummary, encode_path_segment};

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct EphemeralPaneInput {
    pub pane_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

#[derive(serde::Deserialize)]
struct Reply {
    ok: bool,
    project_id: String,
    project: Option<ProjectSummary>,
    #[serde(default)]
    disbanded: bool,
}

impl HubClient {
    fn ephemeral_request(
        &self,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<Reply, HubError> {
        let payload = body.map(|value| value.to_string());
        let response = self.execute_with_rejection(
            method,
            &self.url(path),
            payload.as_deref().map(str::as_bytes),
        )?;
        let reply: Reply = serde_json::from_slice(&response.body)
            .map_err(|error| HubError::Decode(error.to_string()))?;
        if !reply.ok || reply.project_id.is_empty() {
            return Err(HubError::Decode("服务未确认临时团队操作".into()));
        }
        Ok(reply)
    }

    pub fn create_ephemeral_team(
        &self,
        name: Option<&str>,
        panes: &[EphemeralPaneInput],
        max_rounds: Option<u32>,
    ) -> Result<ProjectSummary, HubError> {
        let mut body = serde_json::json!({"panes": panes});
        if let Some(name) = name {
            body["name"] = name.into();
        }
        if let Some(rounds) = max_rounds {
            body["max_rounds"] = rounds.into();
        }
        let reply = self.ephemeral_request("POST", "/api/ephemeral-teams", Some(body))?;
        reply
            .project
            .filter(|p| p.ephemeral && p.id == reply.project_id)
            .ok_or_else(|| HubError::Decode("临时团队信息不匹配".into()))
    }

    pub fn add_ephemeral_pane(
        &self,
        project_id: &str,
        pane: &EphemeralPaneInput,
    ) -> Result<(), HubError> {
        let path = format!("/api/ephemeral-teams/{}/panes", encode_path_segment(project_id));
        let body = serde_json::json!({"panes": [pane]});
        let reply = self.ephemeral_request("POST", &path, Some(body))?;
        if reply.project_id != project_id {
            return Err(HubError::Decode("窗格加入的临时团队不匹配".into()));
        }
        Ok(())
    }

    pub fn disband_ephemeral_team(&self, project_id: &str) -> Result<(), HubError> {
        let path = format!("/api/ephemeral-teams/{}", encode_path_segment(project_id));
        let reply = self.ephemeral_request("DELETE", &path, None)?;
        if reply.project_id != project_id || !reply.disbanded {
            return Err(HubError::Decode("服务未确认解散临时团队".into()));
        }
        Ok(())
    }
}
