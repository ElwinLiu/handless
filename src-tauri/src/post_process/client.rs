use crate::post_process::providers::PostProcessProvider;
use log::debug;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Serialize)]
struct ChatMessage {
    role: String,
    content: String,
}

#[derive(Debug, Serialize)]
struct JsonSchema {
    name: String,
    strict: bool,
    schema: Value,
}

#[derive(Debug, Serialize)]
struct ResponseFormat {
    #[serde(rename = "type")]
    format_type: String,
    json_schema: JsonSchema,
}

#[derive(Debug, Serialize)]
struct ChatCompletionRequest {
    model: String,
    messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<ResponseFormat>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Usage {
    pub completion_tokens: Option<u64>,
    pub prompt_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct ChatCompletionResponse {
    choices: Vec<ChatChoice>,
    usage: Option<Usage>,
}

#[derive(Debug, Deserialize)]
struct ChatChoice {
    message: ChatMessageResponse,
}

#[derive(Debug, Deserialize)]
struct ChatMessageResponse {
    content: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Endpoint {
    Models,
    Chat,
}

fn build_headers(
    provider: &PostProcessProvider,
    api_key: &str,
    endpoint: Endpoint,
) -> Result<HeaderMap, String> {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(
        USER_AGENT,
        HeaderValue::from_static(concat!("Handless/", env!("CARGO_PKG_VERSION"))),
    );
    if provider.id == "openrouter" {
        headers.insert(
            "HTTP-Referer",
            HeaderValue::from_static("https://github.com/ElwinLiu/handless"),
        );
        headers.insert("X-OpenRouter-Title", HeaderValue::from_static("Handless"));
    }
    // Anthropic uses its native API for discovery and OpenAI compatibility for chat.
    if !api_key.is_empty() {
        if provider.id == "anthropic" && endpoint == Endpoint::Models {
            let mut key = HeaderValue::from_str(api_key)
                .map_err(|e| format!("Invalid API key header value: {e}"))?;
            key.set_sensitive(true);
            headers.insert("x-api-key", key);
            headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
        } else {
            let mut auth = HeaderValue::from_str(&format!("Bearer {api_key}"))
                .map_err(|e| format!("Invalid authorization header value: {e}"))?;
            auth.set_sensitive(true);
            headers.insert(AUTHORIZATION, auth);
        }
    }
    Ok(headers)
}

/// Create an HTTP client with provider-specific headers
fn create_client(
    provider: &PostProcessProvider,
    api_key: &str,
    endpoint: Endpoint,
) -> Result<reqwest::Client, String> {
    let headers = build_headers(provider, api_key, endpoint)?;
    reqwest::Client::builder()
        .default_headers(headers)
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {}", e))
}

/// Send a chat completion request to an OpenAI-compatible API.
/// Always uses system + user message structure.
/// When json_schema is provided, includes response_format for structured outputs.
pub async fn send_chat_completion(
    provider: &PostProcessProvider,
    api_key: String,
    model: &str,
    user_content: String,
    system_prompt: String,
    json_schema: Option<Value>,
) -> Result<(Option<String>, Option<Usage>), String> {
    let base_url = provider.base_url.trim_end_matches('/');
    let url = format!("{}/chat/completions", base_url);

    debug!("Sending chat completion request to: {}", url);

    let client = create_client(provider, &api_key, Endpoint::Chat)?;

    let messages = vec![
        ChatMessage {
            role: "system".to_string(),
            content: system_prompt,
        },
        ChatMessage {
            role: "user".to_string(),
            content: user_content,
        },
    ];

    // Build response_format if schema is provided
    let response_format = json_schema.map(|schema| ResponseFormat {
        format_type: "json_schema".to_string(),
        json_schema: JsonSchema {
            name: "transcription_output".to_string(),
            strict: true,
            schema,
        },
    });

    let request_body = ChatCompletionRequest {
        model: model.to_string(),
        messages,
        response_format,
    };

    let response = client
        .post(&url)
        .json(&request_body)
        .send()
        .await
        .map_err(|e| format!("HTTP request failed: {}", e))?;

    let status = response.status();
    if !status.is_success() {
        let error_text = response
            .text()
            .await
            .unwrap_or_else(|_| "Failed to read error response".to_string());
        return Err(format!(
            "API request failed with status {}: {}",
            status, error_text
        ));
    }

    let completion: ChatCompletionResponse = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse API response: {}", e))?;

    let content = completion
        .choices
        .first()
        .and_then(|choice| choice.message.content.clone());
    Ok((content, completion.usage))
}

/// Fetch available models from an OpenAI-compatible API
/// Returns a list of model IDs
pub async fn fetch_models(
    provider: &PostProcessProvider,
    api_key: String,
) -> Result<Vec<String>, String> {
    let base_url = provider.base_url.trim_end_matches('/');
    let url = format!("{}/models", base_url);

    debug!("Fetching models from: {}", url);

    let client = create_client(provider, &api_key, Endpoint::Models)?;

    let response = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Failed to fetch models: {}", e))?;

    let status = response.status();
    if !status.is_success() {
        let error_text = response
            .text()
            .await
            .unwrap_or_else(|_| "Unknown error".to_string());
        return Err(format!(
            "Model list request failed ({}): {}",
            status, error_text
        ));
    }

    let parsed: serde_json::Value = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse response: {}", e))?;

    let mut models = Vec::new();

    // Handle OpenAI format: { data: [ { id: "..." }, ... ] }
    if let Some(data) = parsed.get("data").and_then(|d| d.as_array()) {
        for entry in data {
            if let Some(id) = entry.get("id").and_then(|i| i.as_str()) {
                models.push(id.to_string());
            } else if let Some(name) = entry.get("name").and_then(|n| n.as_str()) {
                models.push(name.to_string());
            }
        }
    }
    // Handle array format: [ "model1", "model2", ... ]
    else if let Some(array) = parsed.as_array() {
        for entry in array {
            if let Some(model) = entry.as_str() {
                models.push(model.to_string());
            }
        }
    }

    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_headers_match_each_endpoint_and_redact_keys() -> Result<(), String> {
        for provider in crate::post_process::providers::default_providers() {
            if !provider.base_url.starts_with("https://") {
                continue;
            }
            let chat = build_headers(&provider, "test-secret", Endpoint::Chat)?;
            let models = build_headers(&provider, "test-secret", Endpoint::Models)?;
            assert_eq!(chat[AUTHORIZATION], "Bearer test-secret");
            assert!(!format!("{chat:?}{models:?}").contains("test-secret"));
            assert_eq!(
                chat.contains_key("HTTP-Referer"),
                provider.id == "openrouter"
            );
            if provider.id == "anthropic" {
                assert_eq!(models["x-api-key"], "test-secret");
                assert_eq!(models["anthropic-version"], "2023-06-01");
                assert!(!chat.contains_key("x-api-key"));
            } else {
                assert_eq!(models[AUTHORIZATION], "Bearer test-secret");
            }
            if provider.id == "zai" {
                assert!(!provider.supports_structured_output);
            }
        }
        Ok(())
    }
}
