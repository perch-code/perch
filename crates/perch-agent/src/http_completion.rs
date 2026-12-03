//! Single-shot HTTP completion provider for OpenAI-compatible and
//! Anthropic-compatible corporate AI gateways.
//!
//! Advertises only `AgentCapabilities::SINGLE_SHOT_TEXT` so it is used for
//! lightweight non-tool tasks (PR description rewrites, summaries, issue
//! drafts) without spawning a heavyweight coding-agent CLI.

use std::time::Duration;

use crate::provider::{
    AgentCapabilities, AgentProvider, ProviderDiscovery, ProviderError, ProviderFuture, ProviderId,
    SingleShotSpec,
};

const HTTP_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpDialect {
    /// OpenAI-compatible `POST {base_url}/chat/completions`.
    OpenAi,
    /// Anthropic-compatible `POST {base_url}/messages`.
    Anthropic,
}

/// Configuration for [`HttpCompletionProvider`].
#[derive(Debug, Clone)]
pub struct HttpCompletionConfig {
    pub id: ProviderId,
    pub display_name: String,
    pub dialect: HttpDialect,
    pub base_url: String,
    pub default_model: String,
    pub token_env: Vec<String>,
    /// Optional explicit token (tests only; production configs should use `token_env`).
    pub token: Option<String>,
}

/// Lightweight HTTP provider for single-shot text completions.
pub struct HttpCompletionProvider {
    config: HttpCompletionConfig,
    client: reqwest::Client,
}

impl HttpCompletionProvider {
    pub fn new(config: HttpCompletionConfig) -> Result<Self, ProviderError> {
        let base = config.base_url.trim();
        if base.is_empty() {
            return Err(ProviderError::InvalidConfig {
                provider: config.id.clone(),
                detail: "base_url must be non-empty".into(),
            });
        }
        let client = reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            .user_agent("perch")
            .build()
            .map_err(|e| ProviderError::Network {
                provider: config.id.clone(),
                message: e.to_string(),
            })?;
        Ok(Self { config, client })
    }

    fn resolve_token(&self) -> Option<String> {
        for var in &self.config.token_env {
            if let Ok(val) = std::env::var(var) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        self.config
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    }
}

impl AgentProvider for HttpCompletionProvider {
    fn id(&self) -> &ProviderId {
        &self.config.id
    }

    fn display_name(&self) -> &str {
        &self.config.display_name
    }

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities::SINGLE_SHOT_TEXT
    }

    fn discover(&self) -> ProviderFuture<'_, Result<ProviderDiscovery, ProviderError>> {
        let id = self.config.id.clone();
        let display_name = self.config.display_name.clone();
        let model = self.config.default_model.clone();
        Box::pin(async move {
            Ok(ProviderDiscovery {
                id,
                display_name,
                version: None,
                models: if model.is_empty() {
                    Vec::new()
                } else {
                    vec![model]
                },
                capabilities: AgentCapabilities::SINGLE_SHOT_TEXT,
            })
        })
    }

    fn run_single_shot<'a>(
        &'a self,
        spec: SingleShotSpec,
    ) -> ProviderFuture<'a, Result<String, ProviderError>> {
        Box::pin(async move {
            let model = spec
                .model
                .as_deref()
                .filter(|m| !m.is_empty())
                .unwrap_or(&self.config.default_model);
            let base = self.config.base_url.trim_end_matches('/');
            let token = self.resolve_token();

            match self.config.dialect {
                HttpDialect::OpenAi => {
                    let mut messages = Vec::new();
                    if let Some(sys) = spec.system.as_deref().filter(|s| !s.is_empty()) {
                        messages.push(serde_json::json!({ "role": "system", "content": sys }));
                    }
                    messages.push(serde_json::json!({ "role": "user", "content": spec.prompt }));
                    let mut body = serde_json::json!({
                        "model": model,
                        "messages": messages,
                    });
                    if let Some(max) = spec.max_tokens {
                        body["max_tokens"] = serde_json::json!(max);
                    }

                    let mut req = self
                        .client
                        .post(format!("{base}/chat/completions"))
                        .header("Content-Type", "application/json")
                        .body(body.to_string());
                    if let Some(tok) = token {
                        req = req.header("Authorization", format!("Bearer {tok}"));
                    }
                    let resp = req.send().await.map_err(|e| ProviderError::Network {
                        provider: self.config.id.clone(),
                        message: e.to_string(),
                    })?;
                    let status = resp.status();
                    let text = resp.text().await.map_err(|e| ProviderError::Network {
                        provider: self.config.id.clone(),
                        message: e.to_string(),
                    })?;
                    if !status.is_success() {
                        return Err(ProviderError::HttpStatus {
                            provider: self.config.id.clone(),
                            status: status.as_u16(),
                            body: text,
                        });
                    }
                    let val: serde_json::Value =
                        serde_json::from_str(&text).map_err(|e| ProviderError::Decode {
                            provider: self.config.id.clone(),
                            message: e.to_string(),
                        })?;
                    val["choices"][0]["message"]["content"]
                        .as_str()
                        .map(ToString::to_string)
                        .ok_or_else(|| ProviderError::Decode {
                            provider: self.config.id.clone(),
                            message: "missing choices[0].message.content".into(),
                        })
                }
                HttpDialect::Anthropic => {
                    let mut body = serde_json::json!({
                        "model": model,
                        "max_tokens": spec.max_tokens.unwrap_or(2048),
                        "messages": [{ "role": "user", "content": spec.prompt }],
                    });
                    if let Some(sys) = spec.system.as_deref().filter(|s| !s.is_empty()) {
                        body["system"] = serde_json::json!(sys);
                    }

                    let mut req = self
                        .client
                        .post(format!("{base}/messages"))
                        .header("Content-Type", "application/json")
                        .header("anthropic-version", "2023-06-01")
                        .body(body.to_string());
                    if let Some(tok) = token {
                        req = req.header("x-api-key", tok);
                    }
                    let resp = req.send().await.map_err(|e| ProviderError::Network {
                        provider: self.config.id.clone(),
                        message: e.to_string(),
                    })?;
                    let status = resp.status();
                    let text = resp.text().await.map_err(|e| ProviderError::Network {
                        provider: self.config.id.clone(),
                        message: e.to_string(),
                    })?;
                    if !status.is_success() {
                        return Err(ProviderError::HttpStatus {
                            provider: self.config.id.clone(),
                            status: status.as_u16(),
                            body: text,
                        });
                    }
                    let val: serde_json::Value =
                        serde_json::from_str(&text).map_err(|e| ProviderError::Decode {
                            provider: self.config.id.clone(),
                            message: e.to_string(),
                        })?;
                    val["content"][0]["text"]
                        .as_str()
                        .map(ToString::to_string)
                        .ok_or_else(|| ProviderError::Decode {
                            provider: self.config.id.clone(),
                            message: "missing content[0].text".into(),
                        })
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn mock_server(
        expected_path: &'static str,
        expected_header: &'static str,
        response_body: &'static str,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = socket.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.contains(expected_path), "unexpected req: {req}");
            assert!(
                req.to_ascii_lowercase().contains(expected_header),
                "missing header {expected_header} in: {req}"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                response_body.len(),
                response_body
            );
            let _ = socket.write_all(resp.as_bytes()).await;
            let _ = socket.shutdown().await;
        });
        (format!("http://{addr}"), task)
    }

    #[tokio::test]
    async fn openai_compatible_gateway_completes_single_shot_prompt() {
        let (base, server) = mock_server(
            "POST /v1/chat/completions",
            "authorization: bearer gw-tok",
            r#"{"choices":[{"message":{"content":"Concise PR summary."}}]}"#,
        )
        .await;

        let provider = HttpCompletionProvider::new(HttpCompletionConfig {
            id: ProviderId::new("corp-openai"),
            display_name: "Corp OpenAI".into(),
            dialect: HttpDialect::OpenAi,
            base_url: format!("{base}/v1"),
            default_model: "claude-sonnet-4-6".into(),
            token_env: vec![],
            token: Some("gw-tok".into()),
        })
        .unwrap();

        assert_eq!(provider.capabilities(), AgentCapabilities::SINGLE_SHOT_TEXT);
        let out = provider
            .run_single_shot(SingleShotSpec {
                model: None,
                system: Some("Summarize".into()),
                prompt: "Diff".into(),
                max_tokens: Some(256),
            })
            .await
            .unwrap();
        assert_eq!(out, "Concise PR summary.");
        server.abort();
    }

    #[tokio::test]
    async fn anthropic_compatible_gateway_completes_single_shot_prompt() {
        let (base, server) = mock_server(
            "POST /messages",
            "x-api-key: anth-tok",
            r#"{"content":[{"type":"text","text":"Clean issue draft."}]}"#,
        )
        .await;

        let provider = HttpCompletionProvider::new(HttpCompletionConfig {
            id: ProviderId::new("corp-anthropic"),
            display_name: "Corp Anthropic".into(),
            dialect: HttpDialect::Anthropic,
            base_url: base,
            default_model: "claude-sonnet-4-6".into(),
            token_env: vec![],
            token: Some("anth-tok".into()),
        })
        .unwrap();

        let out = provider
            .run_single_shot(SingleShotSpec {
                model: None,
                system: None,
                prompt: "Draft issue".into(),
                max_tokens: None,
            })
            .await
            .unwrap();
        assert_eq!(out, "Clean issue draft.");
        server.abort();
    }
}
