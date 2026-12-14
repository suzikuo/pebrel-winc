//! Read-only compatibility loader for the legacy provider store.
//!
//! Provider configuration UI has been removed, but existing `pebrel_providers.json`
//! files and OS-store credentials still configure the optional prediction adapter.

use std::io;
use std::path::PathBuf;

use serde::Deserialize;

const STORE_FILE: &str = "pebrel_providers.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ProviderKind {
    OpenAi,
    Anthropic,
    Google,
    Ollama,
    OpenRouter,
    Qwen,
    DeepSeek,
    Kimi,
    Zhipu,
    Doubao,
    Mimo,
    AzureOpenAi,
    Custom,
}

impl ProviderKind {
    fn default_base_url(self) -> &'static str {
        match self {
            Self::OpenAi => "https://api.openai.com/v1",
            Self::Anthropic => "https://api.anthropic.com/v1",
            Self::Google => "https://generativelanguage.googleapis.com/v1beta",
            Self::Ollama => "http://localhost:11434/v1",
            Self::OpenRouter => "https://openrouter.ai/api/v1",
            Self::Qwen => "https://dashscope.aliyuncs.com/compatible-mode/v1",
            Self::DeepSeek => "https://api.deepseek.com/v1",
            Self::Kimi => "https://api.moonshot.ai/v1",
            Self::Zhipu => "https://open.bigmodel.cn/api/paas/v4",
            Self::Doubao => "https://ark.cn-beijing.volces.com/api/v3",
            Self::Mimo => "https://api.xiaomimimo.com/v1",
            Self::AzureOpenAi => "https://{resource}.openai.azure.com/openai/deployments",
            Self::Custom => "",
        }
    }

    fn default_model(self) -> &'static str {
        match self {
            Self::OpenAi => "gpt-5.4-mini",
            Self::Anthropic => "claude-sonnet-4-5",
            Self::Google => "gemini-2.5-flash",
            Self::Ollama => "qwen3",
            Self::OpenRouter => "openai/gpt-5.4-mini",
            Self::Qwen => "qwen3.7-plus",
            Self::DeepSeek => "deepseek-chat",
            Self::Kimi => "kimi-k2.6",
            Self::Zhipu => "glm-5.1",
            Self::Doubao => "doubao-seed-2-0-pro-260215",
            Self::Mimo => "mimo-v2.5-pro",
            Self::AzureOpenAi => "gpt-4o",
            Self::Custom => "",
        }
    }

    pub(super) fn requires_api_key(self) -> bool {
        !matches!(self, Self::Ollama)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct PredictionProvider {
    pub id: String,
    pub kind: ProviderKind,
    #[serde(default = "default_base_url")]
    pub base_url: String,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default)]
    pub wire_api: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub full_url: bool,
}

fn default_base_url() -> String {
    ProviderKind::OpenAi.default_base_url().to_owned()
}

fn default_model() -> String {
    ProviderKind::OpenAi.default_model().to_owned()
}

impl PredictionProvider {
    #[cfg(test)]
    pub(super) fn preset(kind: ProviderKind, id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind,
            base_url: kind.default_base_url().to_owned(),
            model: kind.default_model().to_owned(),
            wire_api: String::new(),
            enabled: true,
            full_url: false,
        }
    }
}

#[derive(Deserialize)]
struct ProviderStore {
    #[serde(default)]
    providers: Vec<PredictionProvider>,
}

fn store_path() -> PathBuf {
    crate::platform::dirs::data_dir().join(STORE_FILE)
}

pub(super) fn load_provider(id: &str) -> Option<PredictionProvider> {
    let text = std::fs::read_to_string(store_path()).ok()?;
    find_provider(&text, id)
}

fn find_provider(text: &str, id: &str) -> Option<PredictionProvider> {
    serde_json::from_str::<ProviderStore>(text)
        .ok()?
        .providers
        .into_iter()
        .find(|provider| provider.id == id)
}

pub(super) fn load_api_key(id: &str) -> io::Result<Option<Vec<u8>>> {
    crate::ssh_credentials::load_generic_secret(&format!("Pebrel/AI/{id}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_provider_store_remains_readable_with_unknown_fields() {
        let legacy = r#"{
            "active_id": "preset-openai",
            "providers": [
                {
                    "id": "preset-openai",
                    "name": "OpenAI",
                    "kind": "open_ai",
                    "base_url": "https://api.openai.com/v1",
                    "model": "gpt-5.4-mini",
                    "wire_api": "responses",
                    "enabled": true,
                    "api_key_set": true,
                    "api_key_hint": "••••1234",
                    "codex_goals": true,
                    "newer_unknown_field": {"ignored": true}
                },
                {
                    "id": "local-ollama",
                    "kind": "ollama",
                    "base_url": "http://localhost:11434/v1",
                    "model": "qwen3",
                    "enabled": true
                }
            ],
            "cli_active": {"codex": "preset-openai"}
        }"#;
        let openai = find_provider(legacy, "preset-openai").unwrap();
        assert_eq!(openai.kind, ProviderKind::OpenAi);
        assert_eq!(openai.wire_api, "responses");
        assert!(openai.enabled);
        assert!(openai.kind.requires_api_key());
        let ollama = find_provider(legacy, "local-ollama").unwrap();
        assert_eq!(ollama.kind, ProviderKind::Ollama);
        assert!(!ollama.kind.requires_api_key());
        assert!(find_provider(legacy, "missing").is_none());
        assert!(find_provider("not json", "preset-openai").is_none());
    }
}
