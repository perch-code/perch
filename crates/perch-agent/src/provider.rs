//! Trait-based agent/model provider abstraction (`AgentProvider`),
//! capability bitflags, and dynamic `ProviderRegistry`.
//!
//! Replaces closed four-variant backend dispatch for new providers (ACP agents
//! such as `pi` or OpenCode, and single-shot HTTP gateway providers) while
//! remaining compatible with existing CLI backends.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use bitflags::bitflags;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Boxed `Send` future for object-safe async provider methods.
pub type ProviderFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Stable configuration identifier for an agent/model provider, matching the
/// table key in `[agent.providers.<id>]` (e.g. `"claude"`, `"codex"`,
/// `"opencode"`, `"pi"`, `"corp-http"`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProviderId(pub String);

impl ProviderId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

bitflags! {
    /// Capabilities advertised by an `AgentProvider` so the engine and UI
    /// adapt pickers, concurrency pools, and settings dynamically.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(transparent)]
    pub struct AgentCapabilities: u32 {
        /// Multi-turn read-only Q&A with codebase tools.
        const INTERACTIVE_ASK   = 1 << 0;
        /// Editing files and running commands in a worktree.
        const WORK_EDIT         = 1 << 1;
        /// Structured JSON-schema code review findings.
        const STRUCTURED_REVIEW = 1 << 2;
        /// Lightweight non-tool text completion (summaries, rewrites, issue drafts).
        const SINGLE_SHOT_TEXT  = 1 << 3;
        /// Fast / Ultrafast model speed tiers.
        const SPEED_TIERS       = 1 << 4;
        /// OS / CLI sandbox toggle supported.
        const SANDBOX           = 1 << 5;
        /// Quota / usage polling supported.
        const USAGE_POLLING     = 1 << 6;
    }
}

/// Errors returned by an `AgentProvider`.
#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("provider `{provider}` does not support {operation}")]
    Unsupported {
        provider: ProviderId,
        operation: &'static str,
    },
    #[error("provider `{provider}` has invalid configuration: {detail}")]
    InvalidConfig {
        provider: ProviderId,
        detail: String,
    },
    #[error("provider `{provider}` returned HTTP {status}: {body}")]
    HttpStatus {
        provider: ProviderId,
        status: u16,
        body: String,
    },
    #[error("network error talking to provider `{provider}`: {message}")]
    Network {
        provider: ProviderId,
        message: String,
    },
    #[error("could not decode response from provider `{provider}`: {message}")]
    Decode {
        provider: ProviderId,
        message: String,
    },
}

/// Discovery metadata returned by a provider at startup or settings refresh.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderDiscovery {
    pub id: ProviderId,
    pub display_name: String,
    pub version: Option<String>,
    pub models: Vec<String>,
    pub capabilities: AgentCapabilities,
}

/// Input for a lightweight single-shot text completion (description rewrite,
/// PR summary, issue draft) that needs no filesystem or shell tools.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SingleShotSpec {
    pub model: Option<String>,
    pub system: Option<String>,
    pub prompt: String,
    pub max_tokens: Option<u32>,
}

/// Core trait for pluggable agent and model providers.
pub trait AgentProvider: Send + Sync {
    fn id(&self) -> &ProviderId;
    fn display_name(&self) -> &str;
    fn capabilities(&self) -> AgentCapabilities;

    fn default_model(&self) -> Option<&str> {
        None
    }

    fn discover(&self) -> ProviderFuture<'_, Result<ProviderDiscovery, ProviderError>>;

    fn run_single_shot<'a>(
        &'a self,
        spec: SingleShotSpec,
    ) -> ProviderFuture<'a, Result<String, ProviderError>> {
        let _ = spec;
        let provider = self.id().clone();
        Box::pin(async move {
            Err(ProviderError::Unsupported {
                provider,
                operation: "single_shot",
            })
        })
    }
}

/// Dynamic registry of configured agent/model providers keyed by `ProviderId`.
#[derive(Default, Clone)]
pub struct ProviderRegistry {
    providers: BTreeMap<ProviderId, Arc<dyn AgentProvider>>,
}

impl ProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, provider: Arc<dyn AgentProvider>) {
        self.providers.insert(provider.id().clone(), provider);
    }

    pub fn get(&self, id: &ProviderId) -> Option<Arc<dyn AgentProvider>> {
        self.providers.get(id).cloned()
    }

    pub fn get_by_str(&self, id: &str) -> Option<Arc<dyn AgentProvider>> {
        if let Some(exact) = self.providers.get(&ProviderId::new(id)) {
            return Some(Arc::clone(exact));
        }
        let mut matches = self
            .providers
            .iter()
            .filter(|(key, _)| key.as_str().eq_ignore_ascii_case(id));
        let (_, candidate) = matches.next()?;
        matches.next().is_none().then(|| Arc::clone(candidate))
    }

    pub fn iter(&self) -> impl Iterator<Item = (&ProviderId, &Arc<dyn AgentProvider>)> {
        self.providers.iter()
    }

    pub fn with_capability(&self, cap: AgentCapabilities) -> Vec<Arc<dyn AgentProvider>> {
        self.providers
            .values()
            .filter(|p| p.capabilities().contains(cap))
            .cloned()
            .collect()
    }

    pub fn len(&self) -> usize {
        self.providers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct StubProvider {
        id: ProviderId,
        caps: AgentCapabilities,
    }

    impl AgentProvider for StubProvider {
        fn id(&self) -> &ProviderId {
            &self.id
        }
        fn display_name(&self) -> &str {
            self.id.as_str()
        }
        fn capabilities(&self) -> AgentCapabilities {
            self.caps
        }
        fn discover(&self) -> ProviderFuture<'_, Result<ProviderDiscovery, ProviderError>> {
            let id = self.id.clone();
            let caps = self.caps;
            Box::pin(async move {
                Ok(ProviderDiscovery {
                    id: id.clone(),
                    display_name: id.0,
                    version: None,
                    models: vec!["default".into()],
                    capabilities: caps,
                })
            })
        }
    }

    #[test]
    fn registry_never_routes_ambiguous_case_aliases_to_another_gateway() {
        let mut registry = ProviderRegistry::new();
        for name in ["Cloud", "cloud"] {
            registry.register(Arc::new(StubProvider {
                id: ProviderId::new(name),
                caps: AgentCapabilities::SINGLE_SHOT_TEXT,
            }));
        }
        assert_eq!(registry.get_by_str("cloud").unwrap().id().as_str(), "cloud");
        assert!(registry.get_by_str("CLOUD").is_none());
    }

    #[test]
    fn registry_filters_providers_by_capability() {
        let mut reg = ProviderRegistry::new();
        reg.register(Arc::new(StubProvider {
            id: ProviderId::new("pi"),
            caps: AgentCapabilities::INTERACTIVE_ASK
                | AgentCapabilities::WORK_EDIT
                | AgentCapabilities::STRUCTURED_REVIEW,
        }));
        reg.register(Arc::new(StubProvider {
            id: ProviderId::new("corp-http"),
            caps: AgentCapabilities::SINGLE_SHOT_TEXT,
        }));

        assert_eq!(reg.len(), 2);
        let single_shot = reg.with_capability(AgentCapabilities::SINGLE_SHOT_TEXT);
        assert_eq!(single_shot.len(), 1);
        assert_eq!(single_shot[0].id().as_str(), "corp-http");

        let interactive = reg.with_capability(AgentCapabilities::INTERACTIVE_ASK);
        assert_eq!(interactive.len(), 1);
        assert_eq!(interactive[0].id().as_str(), "pi");
    }
}
