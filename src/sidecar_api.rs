//! Provider requests for the resume matcher.

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Protocol {
    Anthropic,
    Gemini,
    OpenAi,
    Ollama,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    protocol: Protocol,
    endpoint: String,
    key_names: Vec<String>,
    endpoint_environment: Option<String>,
    model_prefix: Option<String>,
    #[serde(default)]
    disable_thinking: bool,
}

pub(crate) fn complete(
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
    provider: &str,
    model: &str,
    system: &str,
    user: &str,
) -> Result<String> {
    use crate::config_engine::{ProviderAdapter, ProviderCredentialOwner};
    let provider = provider.trim();
    let (route, configured_environment) = if let Some(configured) = snapshot.providers.get(provider)
    {
        let definition = &configured.value;
        anyhow::ensure!(
            definition.credential_owner == ProviderCredentialOwner::Local,
            "resume matcher requires a local credential owner",
        );
        let protocol = match definition.adapter {
            ProviderAdapter::OpenaiCompatible => Protocol::OpenAi,
            ProviderAdapter::Anthropic => Protocol::Anthropic,
            _ => bail!("provider `{provider}` has no direct resume matcher adapter"),
        };
        let endpoint = definition
            .endpoint
            .clone()
            .context("missing matcher endpoint")?;
        let key = definition
            .required_environment
            .first()
            .context("missing matcher key name")?;
        let environment = definition
            .environment
            .get(key)
            .map(|value| crate::commands::resume::resolve_env_value_checked(value))
            .transpose()?;
        (
            Route {
                protocol,
                endpoint,
                key_names: vec![key.clone()],
                endpoint_environment: None,
                model_prefix: None,
                disable_thinking: false,
            },
            environment,
        )
    } else {
        let route: Option<Route> = crate::tree::decide(
            "resume-provider",
            &serde_json::json!({}),
            &provider.to_ascii_lowercase(),
            Duration::from_secs(10),
        )?;
        (
            route.with_context(|| format!("unknown resume matcher provider `{provider}`"))?,
            None,
        )
    };
    let base = route
        .endpoint_environment
        .as_ref()
        .and_then(|name| std::env::var(name).ok())
        .filter(|value| !value.is_empty())
        .unwrap_or(route.endpoint);
    let key = configured_environment
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            route.key_names.iter().find_map(|name| {
                std::env::var(name)
                    .ok()
                    .filter(|value| !value.trim().is_empty())
            })
        });
    if key.is_none()
        && let Some(name) = route.key_names.first()
    {
        bail!("missing {name} for resume matcher");
    }
    let protocol = route.protocol;
    let client = crate::http::blocking(Duration::from_secs(60))?;
    let model = match route.model_prefix {
        Some(prefix) if !model.contains('/') => format!("{prefix}{model}"),
        _ => model.to_string(),
    };
    let request = build_request(
        &client,
        protocol,
        &base,
        key.as_deref(),
        &model,
        (system, user),
        route.disable_thinking,
    )?;
    let response: Value = request
        .send()
        .context("send resume matcher request")?
        .error_for_status()
        .context("resume matcher API returned an error")?
        .json()
        .context("decode resume matcher response")?;
    response_text(protocol, &response).ok_or_else(|| anyhow!("resume matcher API returned no text"))
}

fn build_request(
    client: &reqwest::blocking::Client,
    protocol: Protocol,
    base: &str,
    key: Option<&str>,
    model: &str,
    prompt: (&str, &str),
    disable_thinking: bool,
) -> Result<reqwest::blocking::RequestBuilder> {
    let (system, user) = prompt;
    let base = base.trim().trim_end_matches('/');
    Ok(match protocol {
        Protocol::Anthropic => {
            let base = base.strip_suffix("/messages").unwrap_or(base);
            client.post(format!("{base}/messages")).header("anthropic-version", "2023-06-01").header("x-api-key", key.unwrap_or_default()).json(&json!({"model": model, "max_tokens": 4096, "system": system, "messages": [{"role": "user", "content": user}]}))
        }
        Protocol::Gemini => {
            let mut url = reqwest::Url::parse(base)?;
            url.path_segments_mut()
                .map_err(|_| anyhow!("invalid Gemini endpoint"))?
                .pop_if_empty()
                .push("models")
                .push(&format!("{model}:generateContent"));
            client.post(url).header("x-goog-api-key", key.unwrap_or_default()).json(&json!({"systemInstruction": {"parts": [{"text": system}]}, "contents": [{"role": "user", "parts": [{"text": user}]}]}))
        }
        Protocol::OpenAi => {
            let base = base.strip_suffix("/chat/completions").unwrap_or(base);
            let mut body = json!({"model": model, "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}]});
            if disable_thinking {
                body["thinking"] = json!({"type": "disabled"});
            }
            client
                .post(format!("{base}/chat/completions"))
                .bearer_auth(key.unwrap_or_default())
                .json(&body)
        }
        Protocol::Ollama => {
            let request = client.post(format!("{base}/api/chat"));
            let request = if let Some(key) = key {
                request.bearer_auth(key)
            } else {
                request
            };
            request.json(&json!({"model": model, "stream": false, "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}]}))
        }
    })
}

fn response_text(protocol: Protocol, value: &Value) -> Option<String> {
    let text = match protocol {
        Protocol::Anthropic => value
            .get("content")?
            .as_array()?
            .iter()
            .find(|v| v.get("type").and_then(Value::as_str) == Some("text"))?
            .get("text")?,
        Protocol::Gemini => value
            .pointer("/candidates/0/content/parts")?
            .as_array()?
            .iter()
            .find_map(|part| part.get("text"))?,
        Protocol::OpenAi => value.pointer("/choices/0/message/content")?,
        Protocol::Ollama => value.pointer("/message/content")?,
    };
    text.as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_requests_and_responses_follow_their_protocols() {
        let client = reqwest::blocking::Client::new();
        for (protocol, path, response) in [
            (
                Protocol::Anthropic,
                "/v1/messages",
                json!({"content":[{"type":"text","text":"answer"}]}),
            ),
            (
                Protocol::Gemini,
                "/v1/models/test-model:generateContent",
                json!({"candidates":[{"content":{"parts":[{"text":"answer"}]}}]}),
            ),
            (
                Protocol::OpenAi,
                "/v1/chat/completions",
                json!({"choices":[{"message":{"content":"answer"}}]}),
            ),
            (
                Protocol::Ollama,
                "/v1/api/chat",
                json!({"message":{"content":"answer"}}),
            ),
        ] {
            let request = build_request(
                &client,
                protocol,
                "https://example.test/v1",
                Some("test-key"),
                "test-model",
                ("system text", "user text"),
                false,
            )
            .unwrap()
            .build()
            .unwrap();
            assert_eq!(request.url().path(), path);
            let body: Value =
                serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
            match protocol {
                Protocol::Anthropic => {
                    assert_eq!(request.headers()["x-api-key"], "test-key");
                    assert_eq!(body["system"], "system text");
                    assert_eq!(body["messages"][0]["content"], "user text");
                }
                Protocol::Gemini => {
                    assert_eq!(request.headers()["x-goog-api-key"], "test-key");
                    assert_eq!(body["systemInstruction"]["parts"][0]["text"], "system text");
                    assert_eq!(body["contents"][0]["parts"][0]["text"], "user text");
                }
                Protocol::OpenAi | Protocol::Ollama => {
                    assert_eq!(request.headers()["authorization"], "Bearer test-key");
                    assert_eq!(body["messages"][0]["content"], "system text");
                    assert_eq!(body["messages"][1]["content"], "user text");
                }
            }
            assert_eq!(
                response_text(protocol, &response).as_deref(),
                Some("answer")
            );
        }
    }
}
