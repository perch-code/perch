//! Dynamic `ProviderRegistry` construction from `[agent.providers.*]` in
//! `config.toml` for single-shot HTTP gateway providers (`http_openai`,
//! `http_anthropic`), plus per-backend gateway environment extraction.

use std::sync::Arc;

use perch_agent::{
    AgentProvider, HttpCompletionConfig, HttpCompletionProvider, HttpDialect, ProviderId,
    ProviderRegistry,
};
use perch_core::AgentConfig;

/// Extract per-backend gateway environment settings from `AgentConfig` without
/// relying on process-global mutable state.
pub fn agent_env_config(
    agent: &AgentConfig,
    backend: perch_agent::Backend,
) -> perch_agent::AgentEnvConfig {
    match backend {
        perch_agent::Backend::ClaudeCode => perch_agent::AgentEnvConfig {
            env_passthrough: agent.env_passthrough.clone(),
            env: agent.env.clone(),
            env_commands: agent.env_commands.clone(),
            respect_user_config: false,
        },
        perch_agent::Backend::Codex => perch_agent::AgentEnvConfig {
            env_passthrough: agent.codex.env_passthrough.clone(),
            env: agent.codex.env.clone(),
            env_commands: agent.codex.env_commands.clone(),
            respect_user_config: false,
        },
        perch_agent::Backend::Gemini => perch_agent::AgentEnvConfig {
            env_passthrough: agent.gemini.env_passthrough.clone(),
            env: agent.gemini.env.clone(),
            env_commands: agent.gemini.env_commands.clone(),
            respect_user_config: false,
        },
        perch_agent::Backend::OpenCode => perch_agent::AgentEnvConfig {
            env_passthrough: agent.opencode.env_passthrough.clone(),
            env: agent.opencode.env.clone(),
            env_commands: agent.opencode.env_commands.clone(),
            respect_user_config: agent.opencode.respect_user_config,
        },
    }
}

/// Build a `ProviderRegistry` from `[agent.providers.*]` entries in `config`.
pub fn build_agent_registry(config: &AgentConfig) -> ProviderRegistry {
    let mut registry = ProviderRegistry::new();

    for (id, entry) in &config.providers {
        let provider_id = ProviderId::new(id.clone());
        match entry.adapter.to_ascii_lowercase().as_str() {
            "http_openai" | "http_anthropic" => {
                let Some(base_url) = entry.base_url.as_deref().filter(|u| !u.is_empty()) else {
                    continue;
                };
                let dialect = if entry.adapter.eq_ignore_ascii_case("http_anthropic") {
                    HttpDialect::Anthropic
                } else {
                    HttpDialect::OpenAi
                };
                let default_model = entry
                    .model
                    .clone()
                    .or_else(|| entry.models.first().cloned())
                    .unwrap_or_default();
                if let Ok(http) = HttpCompletionProvider::new(HttpCompletionConfig {
                    id: provider_id,
                    display_name: id.clone(),
                    dialect,
                    base_url: base_url.to_string(),
                    default_model,
                    token_env: entry.token_env.clone(),
                    token: None,
                }) {
                    registry.register(Arc::new(http));
                }
            }
            _ => {}
        }
    }

    registry
}

/// Look up the configured `[agent] summary_provider` if it resolves to a
/// registered provider supporting `SINGLE_SHOT_TEXT`.
pub fn summary_provider(config: &AgentConfig) -> Option<Arc<dyn AgentProvider>> {
    let id = config.summary_provider.as_deref()?;
    let registry = build_agent_registry(config);
    let provider = registry.get_by_str(id)?;
    provider
        .capabilities()
        .contains(perch_agent::AgentCapabilities::SINGLE_SHOT_TEXT)
        .then_some(provider)
}

#[cfg(test)]
mod tests {
    use super::*;
    use perch_core::Config;

    #[test]
    fn builds_dynamic_registry_with_http_gateway_providers() {
        let cfg = Config::parse(
            r#"
            [agent]
            summary_provider = "corp-http"

            [agent.providers.corp-http]
            adapter = "http_openai"
            base_url = "https://gateway.internal.example/v1"
            model = "claude-sonnet-4-6"
            token_env = ["CF_AIG_TOKEN"]

            [agent.providers.corp-anth]
            adapter = "http_anthropic"
            base_url = "https://gateway.internal.example/anthropic"
            model = "claude-sonnet-4-6"
            token_env = ["CF_AIG_TOKEN"]
            "#,
        )
        .unwrap();

        let registry = build_agent_registry(&cfg.agent);
        assert_eq!(registry.len(), 2);
        assert!(registry.get_by_str("corp-http").is_some());
        assert!(registry.get_by_str("corp-anth").is_some());

        let summary = summary_provider(&cfg.agent).unwrap();
        assert_eq!(summary.id().as_str(), "corp-http");
    }
}
