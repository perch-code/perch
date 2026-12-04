//! Single-shot text completions for OpenAI- and Anthropic-compatible gateways.

use std::time::Duration;

use http::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use http::Method;
use perch_core::{AgentProviderConfig, ForgeAuthConfig};
use perch_http::{AccessHeaderProvider, AuthScheme, HttpClient, HttpError, TokenProvider};
use serde_json::{json, Value};

use crate::provider::{
    AgentCapabilities, AgentProvider, ProviderDiscovery, ProviderError, ProviderFuture, ProviderId,
    SingleShotSpec,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpDialect {
    OpenAi,
    Anthropic,
}

/// Configuration for callers constructing a provider directly. Config-file
/// callers use `from_config` for command credentials, access headers and TLS.
#[derive(Clone)]
pub struct HttpCompletionConfig {
    pub id: ProviderId,
    pub display_name: String,
    pub dialect: HttpDialect,
    pub base_url: String,
    pub default_model: String,
    pub token_env: Vec<String>,
    pub token: Option<String>,
}

impl std::fmt::Debug for HttpCompletionConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpCompletionConfig")
            .field("id", &self.id)
            .field("dialect", &self.dialect)
            .field("default_model", &self.default_model)
            .finish_non_exhaustive()
    }
}

const MAX_COMPLETION_BYTES: usize = 2 * 1024 * 1024;

pub struct HttpCompletionProvider {
    id: ProviderId,
    display_name: String,
    models: Vec<String>,
    dialect: HttpDialect,
    endpoint: String,
    client: HttpClient,
}

impl HttpCompletionProvider {
    pub fn new(config: HttpCompletionConfig) -> Result<Self, ProviderError> {
        let entry = AgentProviderConfig {
            adapter: match config.dialect {
                HttpDialect::OpenAi => "http_openai",
                HttpDialect::Anthropic => "http_anthropic",
            }
            .into(),
            base_url: Some(config.base_url),
            model: Some(config.default_model),
            token_env: config.token_env,
            ..Default::default()
        };
        Self::build(config.id, config.display_name, &entry, config.token)
    }

    pub fn from_config(id: &str, entry: &AgentProviderConfig) -> Result<Self, ProviderError> {
        Self::build(ProviderId::new(id), id.to_owned(), entry, None)
    }

    fn build(
        id: ProviderId,
        display_name: String,
        entry: &AgentProviderConfig,
        token: Option<String>,
    ) -> Result<Self, ProviderError> {
        let invalid = |detail: &str| ProviderError::InvalidConfig {
            provider: id.clone(),
            detail: detail.to_owned(),
        };
        let dialect = match entry.adapter.to_ascii_lowercase().as_str() {
            "http_openai" => HttpDialect::OpenAi,
            "http_anthropic" => HttpDialect::Anthropic,
            _ => return Err(invalid("unsupported HTTP completion adapter")),
        };
        let url = entry.gateway_base_url().map_err(invalid)?;
        // Validation guarantees at least one model. The default stays first.
        let mut models = Vec::new();
        for name in entry.gateway_models() {
            if !models.iter().any(|model| model == name) {
                models.push(name.to_owned());
            }
        }
        let base = url.as_str().trim_end_matches('/');
        let route = match dialect {
            HttpDialect::OpenAi => "chat/completions",
            HttpDialect::Anthropic if url.path().trim_end_matches('/').ends_with("/v1") => {
                "messages"
            }
            HttpDialect::Anthropic => "v1/messages",
        };
        let endpoint = format!("{base}/{route}");
        let host = &url[url::Position::BeforeHost..url::Position::AfterPort];
        let require_token =
            !entry.token_env.is_empty() || !entry.token_command.is_empty() || token.is_some();
        let mut tokens = TokenProvider::new(
            id.as_str(),
            ForgeAuthConfig {
                token_env: entry.token_env.clone(),
                token_command: entry.token_command.clone(),
                token,
                ..Default::default()
            },
        );
        if require_token {
            tokens = tokens.require_token();
        }
        let access = entry
            .access
            .clone()
            .map(|cfg| AccessHeaderProvider::new(id.as_str(), host, cfg));
        let default_scheme = match dialect {
            HttpDialect::OpenAi => "bearer",
            HttpDialect::Anthropic => "x-api-key",
        };
        let scheme = match entry.auth_scheme.as_deref().unwrap_or(default_scheme) {
            "bearer" => AuthScheme::Bearer,
            "x-api-key" => AuthScheme::Header {
                name: HeaderName::from_static("x-api-key"),
            },
            _ => return Err(invalid("unknown auth_scheme")),
        };
        let client = HttpClient::with_providers(
            id.as_str(),
            host,
            tokens,
            access,
            entry.tls.clone(),
            scheme,
            &[url.as_str()],
        )
        .and_then(|client| {
            client.with_timeouts(
                Duration::from_secs(entry.connect_timeout_secs.unwrap_or(10)),
                Duration::from_secs(entry.request_timeout_secs.unwrap_or(60)),
            )
        })
        .map_err(|error| invalid(&error.to_string()))?
        .without_redirects()
        .with_max_response_bytes(MAX_COMPLETION_BYTES);
        Ok(Self {
            id,
            display_name,
            dialect,
            models,
            endpoint,
            client,
        })
    }

    fn request_body(&self, spec: &SingleShotSpec) -> Value {
        let model = spec
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or(&self.models[0]);
        let system = spec.system.as_deref().filter(|s| !s.is_empty());
        match self.dialect {
            HttpDialect::OpenAi => {
                let mut messages = Vec::new();
                if let Some(system) = system {
                    messages.push(json!({"role":"system","content":system}));
                }
                messages.push(json!({"role":"user","content":spec.prompt}));
                let mut body = json!({"model":model,"messages":messages});
                if let Some(max) = spec.max_tokens {
                    let name = if reasoning_model(model) {
                        "max_completion_tokens"
                    } else {
                        "max_tokens"
                    };
                    body[name] = json!(max);
                }
                body
            }
            HttpDialect::Anthropic => {
                let mut body = json!({"model":model,"max_tokens":spec.max_tokens.unwrap_or(2048),"messages":[{"role":"user","content":spec.prompt}]});
                if let Some(system) = system {
                    body["system"] = json!(system);
                }
                body
            }
        }
    }

    fn extract_text(&self, value: &Value) -> Result<String, ProviderError> {
        let decode = |message: &str| ProviderError::Decode {
            provider: self.id.clone(),
            message: message.to_owned(),
        };
        let content = match self.dialect {
            HttpDialect::OpenAi => {
                let choice = &value["choices"][0];
                let message = &choice["message"];
                if message["refusal"].as_str().is_some_and(|s| !s.is_empty())
                    || choice["finish_reason"] == "content_filter"
                {
                    return Err(decode("the gateway refused the completion"));
                }
                &message["content"]
            }
            HttpDialect::Anthropic => {
                if value["stop_reason"] == "refusal" {
                    return Err(decode("the gateway refused the completion"));
                }
                &value["content"]
            }
        };
        let mut text = String::new();
        match content {
            Value::String(s) if self.dialect == HttpDialect::OpenAi => text.push_str(s),
            Value::Array(blocks) => {
                for block in blocks {
                    if block["type"] == "refusal" {
                        return Err(decode("the gateway refused the completion"));
                    }
                    if block["type"] == "text" {
                        text.push_str(
                            block["text"]
                                .as_str()
                                .ok_or_else(|| decode("invalid completion text block"))?,
                        );
                    }
                }
            }
            _ => return Err(decode("the completion contains no text")),
        }
        if text.trim().is_empty() {
            return Err(decode("the completion contains no text"));
        }
        Ok(text)
    }
}

fn reasoning_model(model: &str) -> bool {
    let name = model
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase();
    ["gpt-5", "o1", "o3", "o4"].iter().any(|family| {
        name.strip_prefix(family)
            .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with(['-', '.']))
    })
}

impl AgentProvider for HttpCompletionProvider {
    fn id(&self) -> &ProviderId {
        &self.id
    }
    fn display_name(&self) -> &str {
        &self.display_name
    }
    fn default_model(&self) -> Option<&str> {
        self.models.first().map(String::as_str)
    }
    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities::SINGLE_SHOT_TEXT
    }

    fn discover(&self) -> ProviderFuture<'_, Result<ProviderDiscovery, ProviderError>> {
        Box::pin(async {
            Ok(ProviderDiscovery {
                id: self.id.clone(),
                display_name: self.display_name.clone(),
                version: None,
                models: self.models.clone(),
                capabilities: self.capabilities(),
            })
        })
    }

    fn run_single_shot<'a>(
        &'a self,
        spec: SingleShotSpec,
    ) -> ProviderFuture<'a, Result<String, ProviderError>> {
        Box::pin(async move {
            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            if self.dialect == HttpDialect::Anthropic {
                headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
            }
            let body = self.request_body(&spec).to_string();
            let response = self
                .client
                .send_raw(
                    Method::POST,
                    &self.endpoint,
                    Some(body.as_bytes()),
                    &headers,
                )
                .await
                .map_err(|error| match error {
                    HttpError::InvalidRequest(detail) => ProviderError::InvalidConfig {
                        provider: self.id.clone(),
                        detail,
                    },
                    HttpError::Decode(message) => ProviderError::Decode {
                        provider: self.id.clone(),
                        message,
                    },
                    err => ProviderError::Network {
                        provider: self.id.clone(),
                        message: err.to_string(),
                    },
                })?;
            if !response.status.is_success() {
                return Err(ProviderError::HttpStatus {
                    provider: self.id.clone(),
                    status: response.status.as_u16(),
                    body: String::from_utf8_lossy(&response.body).into_owned(),
                });
            }
            let value =
                serde_json::from_slice(&response.body).map_err(|e| ProviderError::Decode {
                    provider: self.id.clone(),
                    message: e.to_string(),
                })?;
            self.extract_text(&value)
        })
    }
}

#[cfg(test)]
mod tests;
