use super::{HubClient, HubError, Member, encode_path_segment};

#[derive(Clone, Debug, serde::Serialize)]
pub struct MemberAgentSelection {
    pub cli: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

/// The outer option omits an unchanged field. The inner option clears its override.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct MemberSettingsUpdate {
    #[serde(flatten)]
    pub agent: Option<MemberAgentSelection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_limit_tokens: Option<Option<u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_ttl_ms: Option<Option<u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keepalive_enabled: Option<Option<bool>>,
}

#[derive(Debug, serde::Deserialize)]
pub struct MemberSettingsResult {
    pub member: Member,
    #[serde(default)]
    pub restarted: bool,
}

impl HubClient {
    pub fn update_member(
        &self,
        project: &str,
        member: &str,
        update: &MemberSettingsUpdate,
    ) -> Result<MemberSettingsResult, HubError> {
        let url = self.url(&format!(
            "/api/projects/{}/members/{}",
            encode_path_segment(project),
            encode_path_segment(member)
        ));
        let body = serde_json::to_vec(update).map_err(|error| HubError::Decode(error.to_string()))?;
        let response = self.execute_with_rejection("PATCH", &url, Some(&body))?;
        serde_json::from_slice(&response.body).map_err(|error| HubError::Decode(error.to_string()))
    }

    pub fn update_member_context_limit(
        &self,
        project: &str,
        member: &str,
        limit: Option<u64>,
    ) -> Result<Member, HubError> {
        self.update_member(project, member, &MemberSettingsUpdate {
            context_limit_tokens: Some(limit),
            ..Default::default()
        }).map(|result| result.member)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, to_value};

    #[test]
    fn member_settings_flatten_agent_and_keep_null_distinct_from_zero_and_false() {
        let mut update = MemberSettingsUpdate {
            agent: Some(MemberAgentSelection { cli: "pi".into(), model: "default".into(), channel: Some("rpc".into()) }),
            cache_ttl_ms: Some(Some(0)),
            keepalive_enabled: Some(Some(false)),
            ..Default::default()
        };
        assert_eq!(to_value(&update).unwrap(), json!({
            "cli": "pi", "model": "default", "channel": "rpc", "cache_ttl_ms": 0, "keepalive_enabled": false,
        }));
        update.agent = None;
        update.cache_ttl_ms = Some(None);
        update.keepalive_enabled = Some(None);
        assert_eq!(to_value(update).unwrap(), json!({"cache_ttl_ms": null, "keepalive_enabled": null}));
    }
}
