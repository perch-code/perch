//! Per-backend CLI environments for interactive and background agent runs.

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
