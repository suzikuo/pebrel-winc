//! Typed client for the Hub's team template catalog and project creation.

use super::{HubClient, HubError, ProjectSummary};

#[derive(Clone, Debug, serde::Deserialize)]
pub struct TeamTemplateCatalog {
    pub default_template: String,
    pub templates: Vec<TeamTemplate>,
    pub clis: Vec<TeamCli>,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct TeamTemplate {
    pub id: String,
    pub name: String,
    pub members: Vec<TeamTemplateMember>,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct TeamTemplateMember {
    pub id: String,
    pub role: String,
    pub cli: String,
    pub model: Option<String>,
    #[serde(default)]
    pub on_leave: bool,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct TeamCli {
    pub id: String,
    pub models: Vec<String>,
    #[serde(default)]
    pub supported_channels: Vec<String>,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct TeamMemberOverride {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub on_leave: bool,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct InitProjectOptions {
    pub root: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub template: String,
    pub members: Vec<TeamMemberOverride>,
    pub start_now: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coordinator_pane_id: Option<i64>,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct InitProjectResult {
    pub project: ProjectSummary,
    pub team_initialized: bool,
    pub start: Option<InitStartResult>,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct InitStartResult {
    pub ok: bool,
    error: Option<String>,
    node_preflight: Option<NodePreflight>,
    #[serde(default)]
    members: Vec<InitMemberResult>,
}

#[derive(Clone, Debug, serde::Deserialize)]
struct NodePreflight {
    message: Option<String>,
    fix_command: Option<String>,
}

#[derive(Clone, Debug, serde::Deserialize)]
struct InitMemberResult {
    id: String,
    error: Option<String>,
    node_preflight: Option<NodePreflight>,
}

impl InitStartResult {
    pub fn failure_detail(&self) -> String {
        let details = self
            .members
            .iter()
            .filter_map(|member| {
                member.error.as_ref().map(|error| {
                    format!(
                        "{} · {}",
                        member.id,
                        start_error(error, member.node_preflight.as_ref())
                    )
                })
            })
            .collect::<Vec<_>>();
        if !details.is_empty() {
            return details.join("\n");
        }
        start_error(self.error.as_deref().unwrap_or_default(), self.node_preflight.as_ref())
    }
}

fn start_error(error: &str, preflight: Option<&NodePreflight>) -> String {
    let Some(preflight) = preflight else { return error.to_owned() };
    let message = preflight.message.as_deref().unwrap_or(error);
    match &preflight.fix_command {
        Some(command) => format!("{message}\n{command}"),
        None => message.to_owned(),
    }
}

impl HubClient {
    pub fn team_templates(&self) -> Result<TeamTemplateCatalog, HubError> {
        self.get_json("/api/templates")
    }

    pub fn init_project(
        &self,
        options: &InitProjectOptions,
    ) -> Result<InitProjectResult, HubError> {
        let body =
            serde_json::to_vec(options).map_err(|error| HubError::Decode(error.to_string()))?;
        let response = self
            .transport
            .execute("POST", &self.url("/api/projects/init"), Some(&body))
            .map_err(HubError::Unavailable)?;
        if !(200..300).contains(&response.status) {
            #[derive(serde::Deserialize)]
            struct Rejection {
                message: Option<String>,
                error: Option<String>,
            }
            let detail = serde_json::from_slice::<Rejection>(&response.body)
                .ok()
                .and_then(|failure| failure.message.or(failure.error));
            return Err(match detail {
                Some(message) => HubError::Rejected { status: response.status, message },
                None => HubError::Http(response.status),
            });
        }
        serde_json::from_slice(&response.body).map_err(|error| HubError::Decode(error.to_string()))
    }
}
