//! Dynamic `ProviderRegistry` construction from `[agent.providers.*]` in
//! `config.toml` for single-shot HTTP gateway providers (`http_openai`,
//! `http_anthropic`), plus per-backend gateway environment extraction.

use std::sync::Arc;

use perch_agent::{AgentProvider, HttpCompletionProvider, ProviderRegistry};
use perch_core::AgentConfig;

/// Extract per-backend gateway environment settings from `AgentConfig` without
/// relying on process-global mutable state.
pub fn agent_env_config(
    config: &perch_core::Config,
    backend: perch_agent::Backend,
) -> perch_agent::AgentEnvConfig {
    agent_env_with_scrub(&config.agent, backend, &config.forge_token_env())
}

pub(crate) fn agent_env_with_scrub(
    agent: &AgentConfig,
    backend: perch_agent::Backend,
    hard_scrub: &[String],
) -> perch_agent::AgentEnvConfig {
    match backend {
        perch_agent::Backend::ClaudeCode => perch_agent::AgentEnvConfig {
            hard_scrub: hard_scrub.to_owned(),
            env_passthrough: agent.env_passthrough.clone(),
            env: agent.env.clone(),
            env_commands: agent.env_commands.clone(),
            respect_user_config: false,
        },
        perch_agent::Backend::Codex => perch_agent::AgentEnvConfig {
            hard_scrub: hard_scrub.to_owned(),
            env_passthrough: agent.codex.env_passthrough.clone(),
            env: agent.codex.env.clone(),
            env_commands: agent.codex.env_commands.clone(),
            respect_user_config: false,
        },
        perch_agent::Backend::Gemini => perch_agent::AgentEnvConfig {
            hard_scrub: hard_scrub.to_owned(),
            env_passthrough: agent.gemini.env_passthrough.clone(),
            env: agent.gemini.env.clone(),
            env_commands: agent.gemini.env_commands.clone(),
            respect_user_config: false,
        },
        perch_agent::Backend::OpenCode => perch_agent::AgentEnvConfig {
            hard_scrub: hard_scrub.to_owned(),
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
        if matches!(
            entry.adapter.to_ascii_lowercase().as_str(),
            "http_openai" | "http_anthropic"
        ) {
            match HttpCompletionProvider::from_config(id, entry) {
                Ok(http) => registry.register(Arc::new(http)),
                Err(error) => {
                    tracing::warn!(provider = id, %error, "HTTP completion provider unavailable")
                }
            }
        }
    }

    registry
}

/// Look up the configured `[agent] summary_provider` if it resolves to a
/// registered provider supporting `SINGLE_SHOT_TEXT`.
pub fn summary_provider(
    config: &AgentConfig,
    registry: &ProviderRegistry,
) -> Option<Arc<dyn AgentProvider>> {
    let id = config.summary_provider.as_deref()?;
    let configured_id = if let Some((exact, _)) = config.providers.get_key_value(id) {
        exact
    } else {
        // Failed providers still own their name. A folded alias must be unique
        // across all declarations, including unavailable gateways.
        let mut aliases = config
            .providers
            .keys()
            .filter(|name| name.eq_ignore_ascii_case(id));
        let candidate = aliases.next()?;
        if aliases.next().is_some() {
            return None;
        }
        candidate
    };
    let provider = registry.get(&perch_agent::ProviderId::new(configured_id))?;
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
    fn broken_gateway_reserves_its_name_even_if_another_case_spelling_is_healthy() {
        let mut cfg = Config::parse(
            r#"
            [agent.providers.Cloud]
            adapter = "http_openai"
            base_url = "bad"
            model = "same"
            [agent.providers.cloud]
            adapter = "http_openai"
            base_url = "https://unrelated.example/v1"
            model = "same"
        "#,
        )
        .unwrap()
        .agent;
        let registry = build_agent_registry(&cfg);
        assert_eq!(registry.len(), 1);
        for id in ["Cloud", "CLOUD"] {
            cfg.summary_provider = Some(id.into());
            assert!(summary_provider(&cfg, &registry).is_none());
        }
        cfg.summary_provider = Some("cloud".into());
        assert_eq!(
            summary_provider(&cfg, &registry).unwrap().id().as_str(),
            "cloud"
        );
        cfg.providers.remove("Cloud");
        cfg.summary_provider = Some("CLOUD".into());
        assert_eq!(
            summary_provider(&cfg, &registry).unwrap().id().as_str(),
            "cloud"
        );
    }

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

        let summary = summary_provider(&cfg.agent, &registry).unwrap();
        assert_eq!(summary.id().as_str(), "corp-http");
    }
}
