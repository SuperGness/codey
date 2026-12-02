use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use reqwest::{
    Client, RequestBuilder,
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE},
};
use serde_json::{Value, json};

use crate::config::{
    PromptOptimizationConfig, UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES,
    UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS, UPSTREAM_PROTOCOL_OPENAI_RESPONSES,
};
use crate::model_list::{self, ModelEndpointError};
use crate::system_proxy_client::SystemProxyClient;

/// Built-in optimizer instruction used when the user leaves the custom
/// instruction empty. The model must return only the rewritten prompt so the
/// result can replace the composer content directly.
pub const DEFAULT_OPTIMIZER_INSTRUCTION: &str = "你是一名资深提示词架构师。接收用户的原始提示词后，在完全保留其原始目标和核心意图的前提下，将其优化为更精确、逻辑严密、指令明确的高效提示词。\n\n优化重点：\n\n- 明确模型角色与专业立场\n- 细化任务步骤与边界约束\n- 规范输出格式与风格要求\n- 消除歧义词汇与冗余表达\n\n严格输出要求：仅输出优化后的提示词正文本身。绝不包含任何前言、开场白、结尾说明、解释性文字或代码块符号（```）。";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const MODELS_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_INPUT_CHARS: usize = 32 * 1024;
const MAX_OUTPUT_CHARS: usize = 64 * 1024;
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_ERROR_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_TOKENS: u32 = 8192;
const MAX_SCALED_TOKENS: u32 = 16_384;
const MAX_MODELS: usize = 2000;
const MAX_MODEL_ID_CHARS: usize = 512;
/// Some relays prefix a JSON body with a UTF-8 byte order mark. Classification
/// and parsing must see the same bytes, so the mark is stripped once at the
/// entry instead of only where the body is classified.
const UTF8_BOM: &[u8] = b"\xef\xbb\xbf";

#[derive(Debug)]
enum ModelListBodyError {
    InvalidJson(serde_json::Error),
    UnsupportedFormat,
    Empty,
}

impl fmt::Display for ModelListBodyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidJson(error) => write!(formatter, "模型列表不是有效 JSON：{error}"),
            Self::UnsupportedFormat => formatter.write_str("模型列表格式不受支持"),
            Self::Empty => formatter.write_str("模型列表为空"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedPromptOptimizationConfig {
    pub base_url: String,
    pub api_key: String,
    pub request_headers: BTreeMap<String, String>,
    /// Overrides the Responses API `store` field when the selected upstream
    /// requires an explicit value. Manual and third-party routes leave this
    /// unset so their existing payload contract is unchanged.
    pub response_store: Option<bool>,
    /// Overrides the Responses API `stream` field when the selected upstream
    /// requires streaming. Manual configurations leave this unset and keep
    /// their historical non-streaming payload.
    pub response_stream: Option<bool>,
    /// Omits Responses API `max_output_tokens` for selected upstreams with a
    /// narrower request schema. Manual and third-party routes keep sending it.
    pub response_omit_max_output_tokens: bool,
    pub model: String,
    pub upstream_protocol: String,
    pub instruction: String,
}

impl ResolvedPromptOptimizationConfig {
    pub fn from_custom(config: &PromptOptimizationConfig) -> Self {
        Self {
            base_url: config.base_url.clone(),
            api_key: config.api_key.clone(),
            request_headers: BTreeMap::new(),
            response_store: None,
            response_stream: None,
            response_omit_max_output_tokens: false,
            model: config.model.clone(),
            upstream_protocol: config.upstream_protocol.clone(),
            instruction: config.instruction.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OptimizationUpstreamProtocol {
    OpenAiResponses,
    OpenAiChatCompletions,
    AnthropicMessages,
}

fn optimization_upstream_protocol(
    config: &ResolvedPromptOptimizationConfig,
) -> Result<OptimizationUpstreamProtocol, String> {
    match config.upstream_protocol.trim() {
        UPSTREAM_PROTOCOL_OPENAI_RESPONSES => Ok(OptimizationUpstreamProtocol::OpenAiResponses),
        UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS => {
            Ok(OptimizationUpstreamProtocol::OpenAiChatCompletions)
        }
        UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES => Ok(OptimizationUpstreamProtocol::AnthropicMessages),
        _ => Err("提示词优化使用了不支持的上游协议".to_string()),
    }
}

#[derive(Clone, Copy)]
enum OptimizerProxyMode {
    System,
    Disabled,
}

fn optimizer_http_client_builder(
    builder: reqwest::ClientBuilder,
    proxy_mode: OptimizerProxyMode,
) -> reqwest::ClientBuilder {
    let builder = builder
        .user_agent(format!("Codey/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none());
    match proxy_mode {
        OptimizerProxyMode::System => builder,
        OptimizerProxyMode::Disabled => builder.no_proxy(),
    }
}

fn build_optimizer_http_client(
    builder: reqwest::ClientBuilder,
    proxy_mode: OptimizerProxyMode,
) -> Result<Client, String> {
    optimizer_http_client_builder(builder, proxy_mode)
        .build()
        .map_err(|error| format!("创建优化 HTTP 客户端失败：{error}"))
}

/// Builds the dedicated HTTP client for optimizer requests. The shared
/// `AppState` client caps connects at 5s, which is too tight for provider
/// relays behind a system proxy (CONNECT + TLS handshake routinely exceed
/// that). The per-request `.timeout()` still bounds the whole call.
pub fn optimizer_http_client() -> Result<SystemProxyClient, String> {
    SystemProxyClient::new_blocking(|| {
        optimizer_http_client_builder(Client::builder(), OptimizerProxyMode::System)
    })
    .map_err(|error| format!("创建优化 HTTP 客户端失败：{error:#}"))
}

/// Builds an optimizer client for Codey's loopback router. Local requests must
/// never inherit the Windows system proxy, even when its bypass list is broken.
pub fn loopback_optimizer_http_client() -> Result<Client, String> {
    build_optimizer_http_client(Client::builder(), OptimizerProxyMode::Disabled)
}

fn request_endpoint(
    base_url: &str,
    protocol: OptimizationUpstreamProtocol,
) -> Result<String, String> {
    let base_url = base_url.trim().trim_end_matches('/');
    if base_url.is_empty() {
        return Err("请先配置 API 地址".to_string());
    }
    crate::config::validate_outbound_api_url(base_url, "API 地址")?;
    match protocol {
        OptimizationUpstreamProtocol::OpenAiResponses => {
            if base_url.ends_with("/responses") {
                Ok(base_url.to_string())
            } else {
                Ok(format!("{base_url}/responses"))
            }
        }
        OptimizationUpstreamProtocol::OpenAiChatCompletions => {
            if base_url.ends_with("/chat/completions") {
                Ok(base_url.to_string())
            } else {
                Ok(format!("{base_url}/chat/completions"))
            }
        }
        OptimizationUpstreamProtocol::AnthropicMessages => {
            if base_url.ends_with("/v1/messages") {
                Ok(base_url.to_string())
            } else if base_url.ends_with("/v1") {
                Ok(format!("{base_url}/messages"))
            } else {
                Ok(format!("{base_url}/v1/messages"))
            }
        }
    }
}

/// Whether a 404 on the built endpoint should trigger the `/v1` retry. The
/// retry only applies when the user supplied a bare base URL that does not
/// already carry the `/v1` prefix or the complete endpoint.
fn v1_retry_endpoint(base_url: &str, protocol: OptimizationUpstreamProtocol) -> Option<String> {
    let base_url = base_url.trim().trim_end_matches('/');
    match protocol {
        OptimizationUpstreamProtocol::OpenAiResponses
            if !base_url.ends_with("/v1") && !base_url.ends_with("/responses") =>
        {
            Some(format!("{base_url}/v1/responses"))
        }
        OptimizationUpstreamProtocol::OpenAiChatCompletions
            if !base_url.ends_with("/v1") && !base_url.ends_with("/chat/completions") =>
        {
            Some(format!("{base_url}/v1/chat/completions"))
        }
        _ => None,
    }
}

/// Builds the first model-list endpoint from the configured manual API base.
#[cfg(test)]
fn models_endpoint(config: &PromptOptimizationConfig) -> Result<String, String> {
    models_endpoints_from_base(&config.base_url).map(|endpoints| endpoints[0].clone())
}

fn models_endpoints_from_base(base_url: &str) -> Result<Vec<String>, String> {
    let base_url = base_url.trim().trim_end_matches('/');
    if base_url.is_empty() {
        return Err("请先配置 OpenAI 兼容 API 地址".to_string());
    }
    crate::config::validate_outbound_api_url(base_url, "API 地址")?;
    model_list::model_endpoints(base_url, false, true).map_err(|error| match error {
        ModelEndpointError::InvalidUrl => "API 地址不是有效的 HTTP(S) 地址".to_string(),
        ModelEndpointError::UnsupportedSchemeOrHost => {
            "API 地址必须是有效的 HTTP(S) 地址".to_string()
        }
    })
}

/// Fetches the model IDs advertised by the configured OpenAI-compatible
/// service (`GET /models`), with the same `/v1` retry and error sanitization
/// as the completion requests. The result keeps upstream order, is deduped
/// and bounded so a misbehaving service cannot balloon the console.
#[cfg(test)]
pub async fn fetch_models(
    client: &Client,
    config: &PromptOptimizationConfig,
) -> Result<Vec<String>, String> {
    if config.api_key.trim().is_empty() {
        return Err("请先配置 API Key".to_string());
    }
    fetch_models_resolved(
        client,
        &ResolvedPromptOptimizationConfig::from_custom(config),
    )
    .await
}

pub async fn fetch_models_resolved(
    client: &Client,
    config: &ResolvedPromptOptimizationConfig,
) -> Result<Vec<String>, String> {
    let endpoints = models_endpoints_from_base(&config.base_url)?;
    let api_key = config.api_key.trim();
    for (index, endpoint) in endpoints.iter().enumerate() {
        let response = authenticated_request(client.get(endpoint), config)
            .header(ACCEPT, "application/json")
            .timeout(MODELS_TIMEOUT)
            .send()
            .await
            .map_err(|error| {
                sanitize_resolved_error(
                    &format!("获取模型列表失败：{}", format_error_chain(&error)),
                    config,
                )
            })?;
        let status = response.status();
        let has_fallback = index + 1 < endpoints.len();
        if has_fallback
            && (matches!(
                status,
                reqwest::StatusCode::NOT_FOUND
                    | reqwest::StatusCode::METHOD_NOT_ALLOWED
                    | reqwest::StatusCode::REQUEST_TIMEOUT
                    | reqwest::StatusCode::TOO_MANY_REQUESTS
            ) || status.is_server_error())
        {
            continue;
        }
        if !status.is_success() {
            let status = status.as_u16();
            let detail =
                sanitize_resolved_error(&response_body_preview(response, api_key).await?, config);
            let detail: String = detail.chars().take(200).collect();
            return Err(format!(
                "获取模型列表失败（HTTP {status}，{endpoint}）：{detail}"
            ));
        }
        let body = read_bounded_body(response, MAX_RESPONSE_BYTES, "模型列表响应", api_key).await?;
        match parse_model_ids(&body) {
            Ok(models) => return Ok(models),
            Err(_) if has_fallback => continue,
            Err(error) => {
                let preview =
                    sanitize_resolved_error(String::from_utf8_lossy(&body).trim(), config);
                let preview: String = preview.chars().take(200).collect();
                let preview = if preview.is_empty() {
                    "空响应".to_string()
                } else {
                    preview
                };
                return Err(format!(
                    "解析模型列表失败（{endpoint}）：{error}。响应摘要：{preview}"
                ));
            }
        }
    }
    Err("服务端没有返回可用模型".to_string())
}

#[cfg(test)]
fn extract_model_ids(value: &Value) -> Vec<String> {
    extract_model_ids_with_recognition(value).1
}

fn parse_model_ids(body: &[u8]) -> Result<Vec<String>, ModelListBodyError> {
    let value = serde_json::from_slice::<Value>(body).map_err(ModelListBodyError::InvalidJson)?;
    let (recognized, models) = extract_model_ids_with_recognition(&value);
    if !recognized {
        return Err(ModelListBodyError::UnsupportedFormat);
    }
    if models.is_empty() {
        return Err(ModelListBodyError::Empty);
    }
    Ok(models)
}

fn extract_model_ids_with_recognition(value: &Value) -> (bool, Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    let mut models = Vec::new();
    let recognized = model_list::visit_model_ids(value, &mut |id| {
        push_model_id(id, &mut seen, &mut models);
        Result::<bool, std::convert::Infallible>::Ok(models.len() < MAX_MODELS)
    })
    .unwrap_or_else(|never| match never {});
    (recognized, models)
}

fn push_model_id(id: &str, seen: &mut std::collections::HashSet<String>, models: &mut Vec<String>) {
    let id = id.trim();
    if id.is_empty()
        || id.chars().count() > MAX_MODEL_ID_CHARS
        || models.len() >= MAX_MODELS
        || !seen.insert(id.to_string())
    {
        return;
    }
    models.push(id.to_string());
}

#[cfg(test)]
pub fn optimizer_payload(config: &PromptOptimizationConfig, text: &str) -> Value {
    optimization_payload(
        &config.model,
        &config.instruction,
        text,
        optimization_upstream_protocol(&ResolvedPromptOptimizationConfig::from_custom(config))
            .expect("test config must use a supported protocol"),
        None,
        None,
        false,
    )
}

fn effective_instruction(instruction: &str) -> &str {
    let instruction = instruction.trim();
    if instruction.is_empty() {
        DEFAULT_OPTIMIZER_INSTRUCTION
    } else {
        instruction
    }
}

fn responses_user_input(text: &str) -> Value {
    json!([{
        "type": "message",
        "role": "user",
        "content": [{
            "type": "input_text",
            "text": text,
        }],
    }])
}

fn optimization_max_tokens(text: &str) -> u32 {
    let chars = text.chars().count().min(u32::MAX as usize) as u32;
    chars
        .saturating_add(2048)
        .clamp(MAX_TOKENS, MAX_SCALED_TOKENS)
}

fn responses_payload(model: &str, instruction: &str, text: &str, max_tokens: u32) -> Value {
    json!({
        "model": model.trim(),
        "instructions": effective_instruction(instruction),
        "input": responses_user_input(text),
        "max_output_tokens": max_tokens,
        "stream": false,
    })
}

fn openai_chat_messages(instruction: &str, text: &str) -> Vec<Value> {
    let mut messages = Vec::new();
    let instruction = effective_instruction(instruction);
    if !instruction.is_empty() {
        messages.push(json!({ "role": "system", "content": instruction }));
    }
    messages.push(json!({ "role": "user", "content": text }));
    messages
}

fn openai_chat_payload(model: &str, instruction: &str, text: &str, max_tokens: u32) -> Value {
    json!({
        "model": model.trim(),
        "messages": openai_chat_messages(instruction, text),
        "max_tokens": max_tokens,
        "stream": false,
    })
}

fn anthropic_payload(model: &str, instruction: &str, text: &str, max_tokens: u32) -> Value {
    json!({
        "model": model.trim(),
        "system": effective_instruction(instruction),
        "messages": [{ "role": "user", "content": text }],
        "max_tokens": max_tokens,
        "stream": false,
    })
}

fn optimization_payload(
    model: &str,
    instruction: &str,
    text: &str,
    protocol: OptimizationUpstreamProtocol,
    response_store: Option<bool>,
    response_stream: Option<bool>,
    response_omit_max_output_tokens: bool,
) -> Value {
    let max_tokens = optimization_max_tokens(text);
    let mut payload = match protocol {
        OptimizationUpstreamProtocol::OpenAiResponses => {
            responses_payload(model, instruction, text, max_tokens)
        }
        OptimizationUpstreamProtocol::OpenAiChatCompletions => {
            openai_chat_payload(model, instruction, text, max_tokens)
        }
        OptimizationUpstreamProtocol::AnthropicMessages => {
            anthropic_payload(model, instruction, text, max_tokens)
        }
    };
    if protocol == OptimizationUpstreamProtocol::OpenAiResponses && response_omit_max_output_tokens
    {
        payload.as_object_mut().unwrap().remove("max_output_tokens");
    }
    if protocol == OptimizationUpstreamProtocol::OpenAiResponses
        && let Some(store) = response_store
    {
        payload["store"] = Value::Bool(store);
    }
    if protocol == OptimizationUpstreamProtocol::OpenAiResponses
        && let Some(stream) = response_stream
    {
        payload["stream"] = Value::Bool(stream);
    }
    payload
}

fn configuration_test_payload(
    model: &str,
    protocol: OptimizationUpstreamProtocol,
    response_store: Option<bool>,
    response_stream: Option<bool>,
    response_omit_max_output_tokens: bool,
) -> Value {
    let mut payload = match protocol {
        OptimizationUpstreamProtocol::OpenAiResponses => json!({
            "model": model,
            "input": responses_user_input("hi"),
            "max_output_tokens": 16,
            "stream": false,
        }),
        OptimizationUpstreamProtocol::OpenAiChatCompletions => {
            openai_chat_payload(model, "", "hi", 16)
        }
        OptimizationUpstreamProtocol::AnthropicMessages => anthropic_payload(model, "", "hi", 16),
    };
    if protocol == OptimizationUpstreamProtocol::OpenAiResponses && response_omit_max_output_tokens
    {
        payload.as_object_mut().unwrap().remove("max_output_tokens");
    }
    if protocol == OptimizationUpstreamProtocol::OpenAiResponses
        && let Some(store) = response_store
    {
        payload["store"] = Value::Bool(store);
    }
    if protocol == OptimizationUpstreamProtocol::OpenAiResponses
        && let Some(stream) = response_stream
    {
        payload["stream"] = Value::Bool(stream);
    }
    payload
}

/// Optimizes a user prompt through a Responses API and returns the rewritten
/// prompt. All returned error messages are
/// sanitized so provider credentials never reach the renderer or logs.
#[cfg(test)]
pub async fn optimize_prompt(
    client: &Client,
    config: &PromptOptimizationConfig,
    text: &str,
) -> Result<String, String> {
    if config.api_key.trim().is_empty() {
        return Err("请先配置 API Key".to_string());
    }
    optimize_prompt_resolved(
        client,
        &ResolvedPromptOptimizationConfig::from_custom(config),
        text,
    )
    .await
}

pub async fn optimize_prompt_resolved(
    client: &Client,
    config: &ResolvedPromptOptimizationConfig,
    text: &str,
) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("请输入要优化的提示词".to_string());
    }
    if text.chars().count() > MAX_INPUT_CHARS {
        return Err(format!("提示词过长，最多支持 {MAX_INPUT_CHARS} 个字符"));
    }
    let protocol = optimization_upstream_protocol(config)?;
    let endpoint = request_endpoint(&config.base_url, protocol)?;
    if config.model.trim().is_empty() {
        return Err("请先配置优化模型".to_string());
    }

    let payload = optimization_payload(
        &config.model,
        &config.instruction,
        text,
        protocol,
        config.response_store,
        config.response_stream,
        config.response_omit_max_output_tokens,
    );
    let response = post_optimization_request(client, &endpoint, config, &payload).await?;
    let status = response.status().as_u16();

    let base_url = config.base_url.trim().trim_end_matches('/');
    if status == 404
        && let Some(v1_endpoint) = v1_retry_endpoint(base_url, protocol)
    {
        let v1_response = post_optimization_request(client, &v1_endpoint, config, &payload).await?;
        return parse_optimized_response(v1_response, &v1_endpoint, config, protocol).await;
    }

    // A successful HTTP response may already represent a billed generation.
    // Invalid output is not evidence that trying another URL is safe.
    parse_optimized_response(response, &endpoint, config, protocol).await
}

/// Sends a minimal Responses request to verify connectivity and
/// credentials. Returns the HTTP status, endpoint and a sanitized response
/// preview so the console can show the outcome without a full optimization.
#[cfg(test)]
pub async fn test_configuration(
    client: &Client,
    config: &PromptOptimizationConfig,
) -> Result<Value, String> {
    if config.api_key.trim().is_empty() {
        return Err("请先配置 API Key".to_string());
    }
    test_configuration_resolved(
        client,
        &ResolvedPromptOptimizationConfig::from_custom(config),
    )
    .await
}

pub async fn test_configuration_resolved(
    client: &Client,
    config: &ResolvedPromptOptimizationConfig,
) -> Result<Value, String> {
    let protocol = optimization_upstream_protocol(config)?;
    let endpoint = request_endpoint(&config.base_url, protocol)?;
    let model = config.model.trim();
    if model.is_empty() {
        return Err("请先配置优化模型".to_string());
    }
    let payload = configuration_test_payload(
        model,
        protocol,
        config.response_store,
        config.response_stream,
        config.response_omit_max_output_tokens,
    );
    let response = post_optimization_request(client, &endpoint, config, &payload).await?;
    let status = response.status().as_u16();

    let base_url = config.base_url.trim().trim_end_matches('/');
    if status == 404
        && let Some(v1_endpoint) = v1_retry_endpoint(base_url, protocol)
    {
        let v1_response = post_optimization_request(client, &v1_endpoint, config, &payload).await?;
        return configuration_test_result(v1_response, &v1_endpoint, config).await;
    }

    configuration_test_result(response, &endpoint, config).await
}

async fn configuration_test_result(
    response: reqwest::Response,
    endpoint: &str,
    config: &ResolvedPromptOptimizationConfig,
) -> Result<Value, String> {
    let status = response.status().as_u16();
    let preview = response_body_preview(response, config.api_key.trim()).await?;
    let preview = sanitize_resolved_error(&preview, config)
        .chars()
        .take(280)
        .collect::<String>();
    if status >= 400 {
        return Err(format!(
            "优化 API 连通性测试失败（HTTP {status}，{endpoint}）：{preview}"
        ));
    }
    Ok(json!({
        "httpStatus": status,
        "endpoint": endpoint,
        "responsePreview": preview,
    }))
}

fn authenticated_request(
    mut request: RequestBuilder,
    config: &ResolvedPromptOptimizationConfig,
) -> RequestBuilder {
    let has_custom_authorization = config.request_headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case(AUTHORIZATION.as_str()) && !value.trim().is_empty()
    });
    let protocol = optimization_upstream_protocol(config)
        .unwrap_or(OptimizationUpstreamProtocol::OpenAiResponses);
    if !config.api_key.trim().is_empty() && !has_custom_authorization {
        request = match protocol {
            OptimizationUpstreamProtocol::AnthropicMessages => request
                .header("x-api-key", config.api_key.trim())
                .header("anthropic-version", "2023-06-01"),
            _ => request.bearer_auth(config.api_key.trim()),
        };
    }
    for (name, value) in &config.request_headers {
        if name.eq_ignore_ascii_case(AUTHORIZATION.as_str()) && value.trim().is_empty() {
            continue;
        }
        request = request.header(name, value);
    }
    request
}

async fn post_optimization_request(
    client: &Client,
    endpoint: &str,
    config: &ResolvedPromptOptimizationConfig,
    payload: &Value,
) -> Result<reqwest::Response, String> {
    authenticated_request(client.post(endpoint), config)
        .header(CONTENT_TYPE, "application/json")
        .json(payload)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|error| {
            sanitize_resolved_error(
                &format!("请求优化 API 失败：{}", format_error_chain(&error)),
                config,
            )
        })
}

/// Expands the reqwest error chain (`error sending request …；client error
/// (Connect)；operation timed out`) so transport-level failures show the
/// actual cause instead of only the outer wrapper.
fn format_error_chain(error: &reqwest::Error) -> String {
    let mut message = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        message.push('；');
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

async fn parse_optimized_response(
    response: reqwest::Response,
    endpoint: &str,
    config: &ResolvedPromptOptimizationConfig,
    protocol: OptimizationUpstreamProtocol,
) -> Result<String, String> {
    let status = response.status().as_u16();
    if status >= 400 {
        let detail = sanitize_resolved_error(
            &response_body_preview(response, config.api_key.trim()).await?,
            config,
        );
        let detail: String = detail.chars().take(200).collect();
        return Err(format!(
            "优化 API 请求失败（HTTP {status}，{endpoint}）：{detail}"
        ));
    }
    let body = read_bounded_body(
        response,
        MAX_RESPONSE_BYTES,
        "优化 API 响应",
        config.api_key.trim(),
    )
    .await?;
    let body = strip_utf8_bom(&body);
    if protocol == OptimizationUpstreamProtocol::OpenAiResponses
        && config.response_stream == Some(true)
        && !responses_stream_body_is_json(body)
    {
        let optimized = extract_responses_stream_optimized_text(body).map_err(|error| {
            let preview = sanitize_resolved_error(&error, config);
            format!("优化 API 流式响应无法解析（{endpoint}）：{preview}")
        })?;
        let optimized = optimized.trim();
        if optimized.is_empty() {
            return Err(format!("优化 API 流式响应没有返回文本内容（{endpoint}）"));
        }
        return ensure_optimized_output_within_limit(optimized, endpoint);
    }

    optimized_text_from_json_body(body, endpoint, config, protocol)
}

/// 分类与解析共用的正文切片：带 BOM 的 JSON 会在分类阶段被识别为 JSON，若只在
/// 分类处去掉 BOM，解析阶段仍会因为 BOM 不是合法 JSON 前缀而失败。
fn strip_utf8_bom(body: &[u8]) -> &[u8] {
    body.strip_prefix(UTF8_BOM).unwrap_or(body)
}

/// Streaming requests normally answer with SSE frames, but some relays ignore
/// `stream: true` and return a single JSON body. Both shapes carry the same
/// output contract, so a JSON body is handed to the JSON parser instead of
/// being reported as an unreadable stream.
fn responses_stream_body_is_json(body: &[u8]) -> bool {
    body.iter()
        .find(|byte| !byte.is_ascii_whitespace())
        .is_some_and(|byte| *byte == b'{')
}

fn optimized_text_from_json_body(
    body: &[u8],
    endpoint: &str,
    config: &ResolvedPromptOptimizationConfig,
    protocol: OptimizationUpstreamProtocol,
) -> Result<String, String> {
    let value: Value = serde_json::from_slice(body).map_err(|_| {
        let preview = sanitize_resolved_error(String::from_utf8_lossy(body).trim(), config);
        let preview: String = preview.chars().take(200).collect();
        let preview = if preview.is_empty() {
            "空响应".to_string()
        } else {
            preview
        };
        format!("优化 API 返回的不是有效 JSON（{endpoint}）。响应摘要：{preview}")
    })?;
    if let Some(failure) = json_terminal_error_message(&value, protocol) {
        let failure = sanitize_resolved_error(&failure, config);
        let failure: String = failure.chars().take(200).collect();
        return Err(format!(
            "优化 API 返回了未成功完成的响应（{endpoint}）：{failure}"
        ));
    }
    let optimized = extract_optimized_text(&value, protocol)
        .ok_or_else(|| missing_optimized_text_error(&value, endpoint, protocol, config))?;
    let optimized = optimized.trim();
    if optimized.is_empty() {
        return Err(format!("优化 API 返回了空的优化结果（{endpoint}）"));
    }
    ensure_optimized_output_within_limit(optimized, endpoint)
}

fn ensure_optimized_output_within_limit(optimized: &str, endpoint: &str) -> Result<String, String> {
    if optimized.chars().count() > MAX_OUTPUT_CHARS {
        return Err(format!(
            "优化结果过长，超过上限 {MAX_OUTPUT_CHARS} 个字符（{endpoint}）"
        ));
    }
    Ok(optimized.to_string())
}

/// Reports what the upstream actually returned when a successful HTTP response
/// carries no readable text. An empty `output` array next to billed output
/// tokens is the signature of relays that only assemble content for streamed
/// requests, so the message names those facts instead of only stating that the
/// result is missing.
fn missing_optimized_text_error(
    value: &Value,
    endpoint: &str,
    protocol: OptimizationUpstreamProtocol,
    config: &ResolvedPromptOptimizationConfig,
) -> String {
    let detail = sanitize_resolved_error(&missing_text_detail(value, protocol), config);
    format!("优化 API 响应中缺少优化结果（{endpoint}）：{detail}")
}

fn missing_text_detail(value: &Value, protocol: OptimizationUpstreamProtocol) -> String {
    match protocol {
        OptimizationUpstreamProtocol::OpenAiResponses => {
            let status = value
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("未知");
            let status: String = status.chars().take(40).collect();
            match value.get("output") {
                None => format!("上游响应里没有 output 字段（status={status}）"),
                Some(Value::Array(items)) if items.is_empty() => {
                    match value
                        .pointer("/usage/output_tokens")
                        .and_then(Value::as_u64)
                    {
                        Some(tokens) if tokens > 0 => format!(
                            "上游返回 status={status}，按 {tokens} 个输出 token 计费，但 output 为空；该上游可能只在流式请求下返回内容"
                        ),
                        _ => format!("上游返回 status={status}，但 output 为空"),
                    }
                }
                Some(Value::Array(items)) => format!(
                    "上游返回了 {} 个 output 项，但没有可读取的 output_text 文本",
                    items.len()
                ),
                Some(_) => format!("上游返回 status={status}，但 output 不是数组"),
            }
        }
        OptimizationUpstreamProtocol::OpenAiChatCompletions => {
            if value.pointer("/choices/0/message/content").is_some() {
                "上游返回的 message.content 里没有可读取的文本".to_string()
            } else {
                "上游响应里没有 choices[0].message.content".to_string()
            }
        }
        OptimizationUpstreamProtocol::AnthropicMessages => match value.get("content") {
            None => "上游响应里没有 content 字段".to_string(),
            Some(Value::Array(items)) if items.is_empty() => "上游返回的 content 为空".to_string(),
            Some(Value::Array(_)) => "上游返回的 content 里没有 text 部分".to_string(),
            Some(_) => "上游返回的 content 不是数组".to_string(),
        },
    }
}

fn extract_responses_stream_optimized_text(body: &[u8]) -> Result<String, String> {
    let body = strip_utf8_bom(body);
    let mut cursor = crate::local_router::SseCursor::default();
    let mut delta_text = String::new();
    let mut done_text = String::new();
    let mut completed_text = None;
    let mut saw_output_text_done = false;
    let mut saw_completed = false;
    let mut saw_done_sentinel = false;
    while cursor.consumed < body.len() {
        let (frame, trailing) = match crate::local_router::take_next_sse_frame(body, &mut cursor) {
            Some(frame) => (frame, false),
            None => {
                let frame = &body[cursor.consumed..];
                cursor.consumed = body.len();
                (frame, true)
            }
        };
        if frame.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Some(data) = crate::local_router::sse_frame_data(frame)
            .map_err(|_| "Responses SSE 不是 UTF-8".to_string())?
        else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() {
            continue;
        }
        if data == "[DONE]" {
            saw_done_sentinel = true;
            continue;
        }
        let event: Value = serde_json::from_str(data).map_err(|error| {
            let position = if trailing { "末尾 data" } else { "data" };
            format!("Responses SSE {position} 不是有效 JSON：{error}")
        })?;
        if let Some(message) = responses_stream_error_message(&event) {
            return Err(message);
        }
        match event.get("type").and_then(Value::as_str) {
            Some("response.output_text.delta") => {
                if let Some(delta) = event.get("delta").and_then(Value::as_str) {
                    delta_text.push_str(delta);
                }
            }
            Some("response.output_text.done") => {
                saw_output_text_done = true;
                if let Some(segment) = event.get("text").and_then(Value::as_str) {
                    done_text.push_str(segment);
                }
            }
            Some("response.completed") => {
                saw_completed = true;
                if let Some(response) = event.get("response") {
                    if let Some(failure) = responses_terminal_error_message(response) {
                        return Err(failure);
                    }
                    if let Some(text) =
                        extract_responses_optimized_text(response).filter(|text| !text.is_empty())
                    {
                        completed_text = Some(text);
                    }
                }
            }
            _ => {}
        }
    }
    if !saw_completed && !saw_output_text_done && !saw_done_sentinel {
        return Err("Responses SSE 未收到完成事件，流式响应不完整".to_string());
    }
    if let Some(completed) = completed_text {
        Ok(completed)
    } else if !done_text.is_empty() {
        Ok(done_text)
    } else {
        Ok(delta_text)
    }
}

fn json_terminal_error_message(
    response: &Value,
    protocol: OptimizationUpstreamProtocol,
) -> Option<String> {
    match protocol {
        OptimizationUpstreamProtocol::OpenAiResponses => responses_terminal_error_message(response),
        OptimizationUpstreamProtocol::OpenAiChatCompletions => {
            openai_chat_terminal_error_message(response)
        }
        OptimizationUpstreamProtocol::AnthropicMessages => {
            anthropic_terminal_error_message(response)
        }
    }
}

fn openai_chat_terminal_error_message(response: &Value) -> Option<String> {
    match response
        .pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
    {
        Some("length") => Some("生成因达到输出长度上限被截断（finish_reason=length）".to_string()),
        Some("content_filter") => {
            Some("生成被上游内容安全策略拦截（finish_reason=content_filter）".to_string())
        }
        _ => None,
    }
}

fn anthropic_terminal_error_message(response: &Value) -> Option<String> {
    match response.get("stop_reason").and_then(Value::as_str) {
        Some("max_tokens") => {
            Some("生成因达到输出 token 上限被截断（stop_reason=max_tokens）".to_string())
        }
        Some("model_context_window_exceeded") => Some(
            "生成超出模型上下文窗口上限（stop_reason=model_context_window_exceeded）".to_string(),
        ),
        Some("refusal") => Some("生成被模型拒绝（stop_reason=refusal）".to_string()),
        Some("pause_turn") => Some("生成中途暂停未完成（stop_reason=pause_turn）".to_string()),
        _ => None,
    }
}

/// 终态失败信息，JSON 正文与 SSE 事件共用同一判断：两种响应形式承载同一份
/// `status`、`error` 与 `incomplete_details` 契约，同一种结果不应被一种形式
/// 接受、被另一种形式拒绝。缺少 `status` 的旧响应不视为失败。
fn responses_terminal_error_message(response: &Value) -> Option<String> {
    let status = response.get("status").and_then(Value::as_str);
    let error = response
        .get("error")
        .filter(|error| !error.is_null())
        .filter(|error| error.is_object() || error.is_string());
    if error.is_none() && !matches!(status, Some("failed" | "incomplete")) {
        return None;
    }
    [
        response.pointer("/error/message"),
        response.pointer("/incomplete_details/reason"),
        response.get("message"),
    ]
    .into_iter()
    .flatten()
    .find_map(Value::as_str)
    .map(str::to_string)
    .or_else(|| Some(response.to_string()))
}

fn responses_stream_error_message(event: &Value) -> Option<String> {
    if !matches!(
        event.get("type").and_then(Value::as_str),
        Some("error" | "response.failed" | "response.incomplete")
    ) {
        return None;
    }
    // `error` 事件把失败放在顶层，`response.*` 事件把它包在 `response` 里。
    let response = event
        .get("response")
        .filter(|response| response.is_object())
        .unwrap_or(event);
    responses_terminal_error_message(response)
        .or_else(|| {
            event
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .or_else(|| Some(event.to_string()))
}

fn extract_responses_optimized_text(response: &Value) -> Option<String> {
    if let Some(text) = response.get("output_text").and_then(Value::as_str) {
        return Some(text.to_string());
    }
    let mut text = String::new();
    for item in response.get("output").and_then(Value::as_array)? {
        match item.get("type").and_then(Value::as_str) {
            Some("message") => {}
            // Some OpenAI-compatible providers omit the item type while still
            // marking visible content as `output_text`. Accept only that
            // narrow legacy shape; an explicit non-message type is never a
            // final user-visible response.
            None if item.get("type").is_none() => {}
            _ => continue,
        }
        let Some(content) = item.get("content").and_then(Value::as_array) else {
            continue;
        };
        for part in content {
            if part.get("type").and_then(Value::as_str) != Some("output_text") {
                continue;
            }
            if let Some(segment) = part.get("text").and_then(Value::as_str) {
                text.push_str(segment);
            }
        }
    }
    (!text.is_empty()).then_some(text)
}

fn extract_openai_chat_optimized_text(response: &Value) -> Option<String> {
    let content = response
        .get("choices")
        .and_then(Value::as_array)?
        .first()?
        .get("message")?
        .get("content")?;
    if let Some(text) = content.as_str() {
        return Some(text.to_string());
    }
    let mut text = String::new();
    for item in content.as_array()? {
        if !matches!(
            item.get("type").and_then(Value::as_str),
            Some("text" | "output_text")
        ) {
            continue;
        }
        if let Some(segment) = item
            .get("text")
            .or_else(|| item.get("content"))
            .and_then(Value::as_str)
        {
            text.push_str(segment);
        }
    }
    (!text.is_empty()).then_some(text)
}

fn extract_anthropic_optimized_text(response: &Value) -> Option<String> {
    let mut text = String::new();
    for item in response.get("content").and_then(Value::as_array)? {
        if item.get("type").and_then(Value::as_str) == Some("text")
            && let Some(segment) = item.get("text").and_then(Value::as_str)
        {
            text.push_str(segment);
        }
    }
    (!text.is_empty()).then_some(text)
}

fn extract_optimized_text(
    response: &Value,
    protocol: OptimizationUpstreamProtocol,
) -> Option<String> {
    match protocol {
        OptimizationUpstreamProtocol::OpenAiResponses => extract_responses_optimized_text(response),
        OptimizationUpstreamProtocol::OpenAiChatCompletions => {
            extract_openai_chat_optimized_text(response)
        }
        OptimizationUpstreamProtocol::AnthropicMessages => {
            extract_anthropic_optimized_text(response)
        }
    }
}

async fn read_bounded_body(
    response: reqwest::Response,
    max_bytes: usize,
    label: &str,
    api_key: &str,
) -> Result<Vec<u8>, String> {
    crate::http_response::read_bounded_body(response, max_bytes, label)
        .await
        .map_err(|error| {
            let message = format!("{error:#}");
            if message.contains("超过安全上限") {
                format!("{label}过大，已停止读取")
            } else {
                sanitize_error(&message, api_key)
            }
        })
}

async fn response_body_preview(
    response: reqwest::Response,
    api_key: &str,
) -> Result<String, String> {
    let body =
        read_bounded_body(response, MAX_ERROR_RESPONSE_BYTES, "API 错误响应", api_key).await?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

fn sanitize_error(error: &str, api_key: &str) -> String {
    if api_key.is_empty() {
        return error.to_string();
    }
    error.replace(api_key, "***")
}

fn sanitize_resolved_error(error: &str, config: &ResolvedPromptOptimizationConfig) -> String {
    let mut sanitized = sanitize_error(error, config.api_key.trim());
    for value in config.request_headers.values() {
        let value = value.trim();
        if !value.is_empty() {
            sanitized = sanitized.replace(value, "***");
        }
    }
    sanitized
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn successful_http_with_invalid_output_is_never_replayed() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        for (stream, body) in [
            (false, "<html>invalid output</html>"),
            (false, "{\"output\":[]}"),
            (
                true,
                "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"message\":\"failed\"}}}\n\n",
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 8192];
                assert!(socket.read(&mut request).await.unwrap() > 0);
                socket.write_all(format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
                drop(socket);
                assert!(
                    tokio::time::timeout(std::time::Duration::from_millis(200), listener.accept())
                        .await
                        .is_err()
                );
            });
            let mut config = configured();
            config.base_url = format!("http://{address}");
            let mut resolved = ResolvedPromptOptimizationConfig::from_custom(&config);
            resolved.response_stream = Some(stream);
            let result = optimize_prompt_resolved(
                &Client::builder().no_proxy().build().unwrap(),
                &resolved,
                "test",
            )
            .await;
            assert!(result.is_err());
            server.await.unwrap();
        }
    }

    #[test]
    fn responses_stream_preserves_first_delta_after_bom() {
        let body = "\u{feff}data: {\"type\":\"response.output_text.delta\",\"delta\":\"优化\"}\n\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"结果\"}\n\ndata: [DONE]";
        assert_eq!(
            super::extract_responses_stream_optimized_text(body.as_bytes()).unwrap(),
            "优化结果"
        );
    }

    use super::*;

    #[tokio::test]
    async fn loopback_optimizer_client_bypasses_configured_proxy() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::time::timeout;

        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_address = target.local_addr().unwrap();
        let target_server = tokio::spawn(async move {
            let (mut socket, _) = target.accept().await.unwrap();
            let mut request = [0_u8; 1024];
            let _ = socket.read(&mut request).await.unwrap();
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-length: 6\r\nconnection: close\r\n\r\ntarget",
                )
                .await
                .unwrap();
        });

        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_address = proxy.local_addr().unwrap();
        let proxy_server = tokio::spawn(async move {
            let Ok(Ok((mut socket, _))) = timeout(Duration::from_millis(500), proxy.accept()).await
            else {
                return false;
            };
            let mut request = [0_u8; 1024];
            let _ = socket.read(&mut request).await.unwrap();
            socket
                .write_all(
                    b"HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            true
        });

        let client = build_optimizer_http_client(
            Client::builder().proxy(
                reqwest::Proxy::all(format!("http://{proxy_address}"))
                    .expect("test proxy URL is valid"),
            ),
            OptimizerProxyMode::Disabled,
        )
        .unwrap();
        let response = client
            .get(format!("http://{target_address}/health"))
            .send()
            .await
            .unwrap();

        assert_eq!(response.text().await.unwrap(), "target");
        target_server.await.unwrap();
        assert!(
            !proxy_server.await.unwrap(),
            "loopback request used the proxy"
        );
    }

    #[tokio::test]
    async fn remote_optimizer_client_preserves_configured_proxy() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_address = proxy.local_addr().unwrap();
        let proxy_server = tokio::spawn(async move {
            let (mut socket, _) = proxy.accept().await.unwrap();
            let mut request = [0_u8; 1024];
            let bytes_read = socket.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request[..bytes_read]);
            assert!(
                request.starts_with("GET http://example.invalid/health HTTP/1.1"),
                "{request}"
            );
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\nconnection: close\r\n\r\nproxy",
                )
                .await
                .unwrap();
        });

        let client = build_optimizer_http_client(
            Client::builder().proxy(
                reqwest::Proxy::all(format!("http://{proxy_address}"))
                    .expect("test proxy URL is valid"),
            ),
            OptimizerProxyMode::System,
        )
        .unwrap();
        let response = client
            .get("http://example.invalid/health")
            .send()
            .await
            .unwrap();

        assert_eq!(response.text().await.unwrap(), "proxy");
        proxy_server.await.unwrap();
    }

    fn configured() -> PromptOptimizationConfig {
        PromptOptimizationConfig {
            enabled: true,
            base_url: "https://api.example.com/v1".to_string(),
            api_key: "sk-test-key".to_string(),
            api_key_configured: true,
            model: "gpt-test".to_string(),
            ..PromptOptimizationConfig::default()
        }
    }

    fn test_client() -> Client {
        Client::builder().no_proxy().build().unwrap()
    }

    #[test]
    fn endpoint_building_trims_and_validates() {
        let mut config = configured();
        assert_eq!(
            request_endpoint(
                &config.base_url,
                OptimizationUpstreamProtocol::OpenAiResponses,
            )
            .unwrap(),
            "https://api.example.com/v1/responses"
        );
        config.base_url = "https://api.example.com/v1/".to_string();
        assert_eq!(
            request_endpoint(
                &config.base_url,
                OptimizationUpstreamProtocol::OpenAiResponses,
            )
            .unwrap(),
            "https://api.example.com/v1/responses"
        );
        config.base_url = "http://127.0.0.1:11434".to_string();
        assert_eq!(
            request_endpoint(
                &config.base_url,
                OptimizationUpstreamProtocol::OpenAiResponses,
            )
            .unwrap(),
            "http://127.0.0.1:11434/responses"
        );
        // 直接填写完整端点时不得重复拼接后缀。
        config.base_url = "https://opencode.ai/zen/v1/responses".to_string();
        assert_eq!(
            request_endpoint(
                &config.base_url,
                OptimizationUpstreamProtocol::OpenAiResponses,
            )
            .unwrap(),
            "https://opencode.ai/zen/v1/responses"
        );
        config.base_url = "https://opencode.ai/zen/v1/responses/".to_string();
        assert_eq!(
            request_endpoint(
                &config.base_url,
                OptimizationUpstreamProtocol::OpenAiResponses,
            )
            .unwrap(),
            "https://opencode.ai/zen/v1/responses"
        );
        config.base_url = "  ".to_string();
        assert!(
            request_endpoint(
                &config.base_url,
                OptimizationUpstreamProtocol::OpenAiResponses,
            )
            .unwrap_err()
            .contains("配置")
        );
        config.base_url = "ftp://api.example.com".to_string();
        assert!(
            request_endpoint(
                &config.base_url,
                OptimizationUpstreamProtocol::OpenAiResponses,
            )
            .unwrap_err()
            .contains("HTTP")
        );
        config.base_url = "not a url".to_string();
        assert!(
            request_endpoint(
                &config.base_url,
                OptimizationUpstreamProtocol::OpenAiResponses,
            )
            .unwrap_err()
            .contains("HTTP")
        );
        assert_eq!(
            request_endpoint(
                "https://api.example.com/v1",
                OptimizationUpstreamProtocol::OpenAiChatCompletions,
            )
            .unwrap(),
            "https://api.example.com/v1/chat/completions"
        );
        assert_eq!(
            request_endpoint(
                "https://api.anthropic.com",
                OptimizationUpstreamProtocol::AnthropicMessages,
            )
            .unwrap(),
            "https://api.anthropic.com/v1/messages"
        );
    }

    #[test]
    fn v1_retry_applies_only_to_openai_base_urls_without_v1() {
        assert_eq!(
            v1_retry_endpoint(
                "https://api.example.com/zen",
                OptimizationUpstreamProtocol::OpenAiResponses,
            ),
            Some("https://api.example.com/zen/v1/responses".to_string())
        );
        assert_eq!(
            v1_retry_endpoint(
                "https://api.example.com",
                OptimizationUpstreamProtocol::OpenAiChatCompletions,
            ),
            Some("https://api.example.com/v1/chat/completions".to_string())
        );
        assert!(
            v1_retry_endpoint(
                "https://api.example.com/v1",
                OptimizationUpstreamProtocol::OpenAiResponses,
            )
            .is_none()
        );
        assert!(
            v1_retry_endpoint(
                "https://api.anthropic.com",
                OptimizationUpstreamProtocol::AnthropicMessages,
            )
            .is_none()
        );
    }

    #[test]
    fn models_endpoint_reuses_the_base_url_shapes() {
        let mut config = configured();
        config.base_url = "https://opencode.ai/zen/v1".to_string();
        assert_eq!(
            models_endpoint(&config).unwrap(),
            "https://opencode.ai/zen/v1/models"
        );
        config.base_url = "https://opencode.ai/zen/v1/responses".to_string();
        assert_eq!(
            models_endpoint(&config).unwrap(),
            "https://opencode.ai/zen/v1/models"
        );
        config.base_url = "https://api.example.com".to_string();
        assert_eq!(
            models_endpoint(&config).unwrap(),
            "https://api.example.com/v1/models"
        );
        assert_eq!(
            models_endpoints_from_base("https://api.example.com").unwrap(),
            [
                "https://api.example.com/v1/models",
                "https://api.example.com/models",
            ]
        );
        assert_eq!(
            models_endpoints_from_base("https://api.example.com#").unwrap(),
            [
                "https://api.example.com/v1/models",
                "https://api.example.com/models",
            ]
        );
        config.base_url = "https://api.example.com/v1/responses".to_string();
        assert_eq!(
            models_endpoint(&config).unwrap(),
            "https://api.example.com/v1/models"
        );
        config.base_url = "  ".to_string();
        assert!(models_endpoint(&config).unwrap_err().contains("配置"));
    }

    #[test]
    fn extracts_bounded_deduped_model_ids() {
        let response = json!({
            "data": [
                {"id": " model-a "},
                {"id": "model-b"},
                {"id": "model-a"},
                {"id": ""},
                {"id": "x".repeat(600)},
                {"id": "model-c"},
            ]
        });
        let models = extract_model_ids(&response);
        assert_eq!(models, ["model-a", "model-b", "model-c"]);
        assert_eq!(
            extract_model_ids(&json!({"models": ["Provider-A", "provider-a"]})),
            ["Provider-A", "provider-a"]
        );

        assert_eq!(
            extract_model_ids(&json!({"object": "list"})),
            Vec::<String>::new()
        );
        assert_eq!(
            extract_model_ids(&json!({"data": "nope"})),
            Vec::<String>::new()
        );
        assert_eq!(
            extract_model_ids(&json!({"models": ["model-d", {"name": "model-e"}]})),
            ["model-d", "model-e"]
        );
        assert_eq!(
            extract_model_ids(&json!({"items": [{"model": "model-f"}]})),
            ["model-f"]
        );
    }

    #[tokio::test]
    async fn fetch_models_parses_the_upstream_list_via_local_server() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 8192];
            let _ = socket.read(&mut request).await.unwrap();
            let body = r#"{"object":"list","data":[{"id":"model-a"},{"id":"model-b"}]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });

        let mut config = configured();
        config.base_url = format!("http://{address}");
        let client = test_client();
        let models = fetch_models(&client, &config).await.unwrap();
        assert_eq!(models, ["model-a", "model-b"]);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn fetch_models_retries_alternate_endpoint_after_invalid_json() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for (expected_path, body) in [
                ("/v1/models", "<html>not a model list</html>"),
                ("/models", r#"{"models":["fallback-model"]}"#),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0_u8; 8192];
                let bytes_read = socket.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..bytes_read]);
                assert!(
                    request.starts_with(&format!("GET {expected_path} ")),
                    "{request}"
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });

        let mut config = configured();
        config.base_url = format!("http://{address}");
        let models = fetch_models(&test_client(), &config).await.unwrap();
        assert_eq!(models, ["fallback-model"]);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn configuration_test_rejects_http_errors_and_redacts_the_key() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 8192];
            let _ = socket.read(&mut request).await.unwrap();
            let body = r#"{"error":{"message":"invalid api key sk-test-key"}}"#;
            let response = format!(
                "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });

        let mut config = configured();
        config.base_url = format!("http://{address}/v1");
        let error = test_configuration(&test_client(), &config)
            .await
            .unwrap_err();
        assert!(error.contains("401"), "{error}");
        assert!(error.contains("***"), "{error}");
        assert!(!error.contains("sk-test-key"), "{error}");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn configuration_test_reports_the_v1_retry_response() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for (status, body) in [
                ("404 Not Found", r#"{"error":{"message":"missing route"}}"#),
                (
                    "401 Unauthorized",
                    r#"{"error":{"message":"retry credentials rejected"}}"#,
                ),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0_u8; 8192];
                let _ = socket.read(&mut request).await.unwrap();
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });

        let mut config = configured();
        config.base_url = format!("http://{address}");
        let error = test_configuration(&test_client(), &config)
            .await
            .unwrap_err();
        assert!(error.contains("401"), "{error}");
        assert!(error.contains("/v1/responses"), "{error}");
        assert!(error.contains("retry credentials rejected"), "{error}");
        assert!(!error.contains("missing route"), "{error}");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn chunked_error_response_is_stopped_at_the_preview_limit() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 8192];
            let _ = socket.read(&mut request).await.unwrap();
            let body = "x".repeat(MAX_ERROR_RESPONSE_BYTES + 1);
            let response = format!(
                "HTTP/1.1 401 Unauthorized\r\ncontent-type: text/plain\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n{:X}\r\n{}\r\n0\r\n\r\n",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });

        let mut config = configured();
        config.base_url = format!("http://{address}/v1");
        let error = test_configuration(&test_client(), &config)
            .await
            .unwrap_err();
        assert!(error.contains("过大"), "{error}");
        server.await.unwrap();
    }

    #[test]
    fn payload_uses_custom_instruction_or_the_default() {
        let mut config = configured();
        let payload = optimizer_payload(&config, " 你好 ");
        assert_eq!(payload["instructions"], DEFAULT_OPTIMIZER_INSTRUCTION);
        assert_eq!(payload["input"][0]["content"][0]["text"], " 你好 ");
        assert_eq!(payload["model"], "gpt-test");

        config.instruction = " 简短回复 ".to_string();
        let payload = optimizer_payload(&config, "你好");
        assert_eq!(payload["instructions"], "简短回复");
        assert_eq!(payload["input"][0]["type"], "message");
        assert_eq!(payload["input"][0]["role"], "user");
        assert_eq!(payload["input"][0]["content"][0]["type"], "input_text");
        assert_eq!(payload["input"][0]["content"][0]["text"], "你好");
        assert_eq!(payload["max_output_tokens"], MAX_TOKENS);
        assert_eq!(payload["stream"], false);
        assert!(payload.get("messages").is_none());
    }

    #[test]
    fn configuration_test_payload_uses_a_responses_input_list() {
        let payload = configuration_test_payload(
            "gpt-test",
            OptimizationUpstreamProtocol::OpenAiResponses,
            None,
            None,
            false,
        );
        assert!(payload["input"].is_array());
        assert_eq!(payload["input"][0]["role"], "user");
        assert_eq!(payload["input"][0]["content"][0]["text"], "hi");
        assert!(payload.get("store").is_none());
    }

    #[test]
    fn response_overrides_apply_only_to_responses_payloads() {
        let test_payload = configuration_test_payload(
            "gpt-test",
            OptimizationUpstreamProtocol::OpenAiResponses,
            Some(false),
            Some(true),
            true,
        );
        assert_eq!(test_payload["store"], false);
        assert_eq!(test_payload["stream"], true);
        assert!(test_payload.get("max_output_tokens").is_none());

        let optimization_payload = optimization_payload(
            "gpt-test",
            "保持原意",
            "写个博客",
            OptimizationUpstreamProtocol::OpenAiResponses,
            Some(false),
            Some(true),
            true,
        );
        assert_eq!(optimization_payload["store"], false);
        assert_eq!(optimization_payload["stream"], true);
        assert!(optimization_payload.get("max_output_tokens").is_none());

        let chat_payload = configuration_test_payload(
            "gpt-test",
            OptimizationUpstreamProtocol::OpenAiChatCompletions,
            Some(false),
            Some(true),
            true,
        );
        let anthropic_payload = configuration_test_payload(
            "claude-test",
            OptimizationUpstreamProtocol::AnthropicMessages,
            Some(false),
            Some(true),
            true,
        );
        assert!(chat_payload.get("store").is_none());
        assert!(anthropic_payload.get("store").is_none());
        assert!(chat_payload.get("max_output_tokens").is_none());
        assert!(anthropic_payload.get("max_output_tokens").is_none());
        assert_eq!(chat_payload["stream"], false);
        assert_eq!(anthropic_payload["stream"], false);
    }

    #[test]
    fn third_party_responses_payloads_keep_max_output_tokens() {
        let test_payload = configuration_test_payload(
            "gpt-test",
            OptimizationUpstreamProtocol::OpenAiResponses,
            None,
            None,
            false,
        );
        assert_eq!(test_payload["max_output_tokens"], 16);

        let optimization_payload = optimization_payload(
            "gpt-test",
            "保持原意",
            "写个博客",
            OptimizationUpstreamProtocol::OpenAiResponses,
            None,
            None,
            false,
        );
        assert_eq!(optimization_payload["max_output_tokens"], MAX_TOKENS);
    }

    #[test]
    fn chat_and_anthropic_payloads_and_responses_use_their_native_shapes() {
        let chat = optimization_payload(
            "gpt-test",
            "保持原意",
            "写个博客",
            OptimizationUpstreamProtocol::OpenAiChatCompletions,
            None,
            None,
            false,
        );
        assert_eq!(chat["messages"][0]["role"], "system");
        assert_eq!(chat["messages"][1]["content"], "写个博客");
        assert_eq!(
            extract_optimized_text(
                &json!({"choices":[{"message":{"content":"聊天结果"}}]}),
                OptimizationUpstreamProtocol::OpenAiChatCompletions,
            )
            .as_deref(),
            Some("聊天结果")
        );

        let anthropic = optimization_payload(
            "claude-test",
            "保持原意",
            "写个博客",
            OptimizationUpstreamProtocol::AnthropicMessages,
            None,
            None,
            false,
        );
        assert_eq!(anthropic["system"], "保持原意");
        assert_eq!(anthropic["messages"][0]["content"], "写个博客");
        assert_eq!(
            extract_optimized_text(
                &json!({"content":[{"type":"text","text":"Anthropic 结果"}]}),
                OptimizationUpstreamProtocol::AnthropicMessages,
            )
            .as_deref(),
            Some("Anthropic 结果")
        );
    }

    #[test]
    fn extracts_responses_text_from_convenience_and_output_fields() {
        assert_eq!(
            extract_responses_optimized_text(&json!({"output_text": "直接结果"})).as_deref(),
            Some("直接结果")
        );
        assert_eq!(
            extract_responses_optimized_text(&json!({
                "output": [{
                    "type": "message",
                    "content": [
                        {"type": "output_text", "text": "优化"},
                        {"type": "output_text", "text": "结果"}
                    ]
                }]
            }))
            .as_deref(),
            Some("优化结果")
        );
    }

    #[test]
    fn responses_fallback_excludes_reasoning_and_summary_parts() {
        assert_eq!(
            extract_responses_optimized_text(&json!({
                "output": [
                    {
                        "type": "reasoning",
                        "content": [
                            {"type": "reasoning_text", "text": "先分析用户意图"},
                            {"type": "summary_text", "text": "分析摘要"}
                        ]
                    },
                    {
                        "type": "message",
                        "content": [
                            {"type": "reasoning_text", "text": "仍不能显示"},
                            {"type": "output_text", "text": "只保留最终"},
                            {"type": "output_text", "text": "提示词"}
                        ]
                    },
                    {
                        "type": "analysis",
                        "content": [{"type": "output_text", "text": "不能跨 item 接受"}]
                    }
                ]
            }))
            .as_deref(),
            Some("只保留最终提示词")
        );
    }

    #[test]
    fn chat_content_array_excludes_reasoning_parts() {
        assert_eq!(
            extract_openai_chat_optimized_text(&json!({
                "choices": [{
                    "message": {
                        "content": [
                            {"type": "reasoning", "text": "不应写回输入框"},
                            {"type": "analysis", "content": "分析过程"},
                            {"type": "text", "text": "最终"},
                            {"type": "output_text", "text": "正文"},
                            {"text": "无类型内容也不接受"}
                        ]
                    }
                }]
            }))
            .as_deref(),
            Some("最终正文")
        );
    }

    #[test]
    fn extracts_responses_stream_text_and_errors() {
        let sse = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"优化\"}\n\n",
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"结果\"}\n\n",
            "data: [DONE]\n\n"
        );
        assert_eq!(
            extract_responses_stream_optimized_text(sse.as_bytes()).unwrap(),
            "优化结果"
        );

        let completed = concat!(
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"output_text\":\"最终结果\"}}\n\n"
        );
        assert_eq!(
            extract_responses_stream_optimized_text(completed.as_bytes()).unwrap(),
            "最终结果"
        );

        let completed_without_delta = concat!(
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"reasoning\",\"content\":[{\"type\":\"reasoning_text\",\"text\":\"内部推理\"}]},{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"SSE 最终正文\"}]}]}}\n\n"
        );
        assert_eq!(
            extract_responses_stream_optimized_text(completed_without_delta.as_bytes()).unwrap(),
            "SSE 最终正文"
        );

        let error = concat!(
            "event: response.failed\n",
            "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"message\":\"stream rejected\"}}}\n\n"
        );
        assert_eq!(
            extract_responses_stream_optimized_text(error.as_bytes()).unwrap_err(),
            "stream rejected"
        );
    }

    #[test]
    fn responses_stream_handles_trailing_events_consistently() {
        let delta = json!({"type": "response.output_text.delta", "delta": "优化结果"});
        for terminal in [
            format!(
                "data: {}",
                json!({"type": "response.output_text.done", "text": "优化结果"})
            ),
            format!(
                "data: {}",
                json!({"type": "response.completed", "response": {"output_text": "优化结果"}})
            ),
            format!("data: {delta}\n\ndata: [DONE]"),
        ] {
            for ending in ["", "\n", "\n\n", "\r\n\r\n"] {
                let body = format!("{terminal}{ending}");
                assert_eq!(
                    extract_responses_stream_optimized_text(body.as_bytes()).unwrap(),
                    "优化结果",
                    "{body:?}"
                );
            }
        }

        // 仅有 delta、缺少完成标记的断流响应必须拒绝，不能把半截提示词写回输入框。
        for ending in ["", "\n", "\n\n", "\r\n\r\n"] {
            let truncated = format!("data: {delta}{ending}");
            let error = extract_responses_stream_optimized_text(truncated.as_bytes()).unwrap_err();
            assert!(error.contains("未收到完成事件"), "{error}");
        }
    }

    #[test]
    fn responses_stream_prefers_completed_over_accumulated_done_over_delta() {
        // delta 后收到 done 时，不能因 delta 非空而跳过 done 的完整正文。
        let done_overrides_partial_delta = concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"part\"}\n\n",
            "data: {\"type\":\"response.output_text.done\",\"text\":\"partial now complete\"}\n\n",
        );
        assert_eq!(
            extract_responses_stream_optimized_text(done_overrides_partial_delta.as_bytes())
                .unwrap(),
            "partial now complete"
        );

        // 多个 output_text 分段按顺序拼接，不会只保留最后一段 Option<String>。
        let multi_part_done = concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"第一\"}\n\n",
            "data: {\"type\":\"response.output_text.done\",\"text\":\"第一段完整内容\\n\"}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"第二\"}\n\n",
            "data: {\"type\":\"response.output_text.done\",\"text\":\"第二段完整内容\"}\n\n",
        );
        assert_eq!(
            extract_responses_stream_optimized_text(multi_part_done.as_bytes()).unwrap(),
            "第一段完整内容\n第二段完整内容"
        );

        // response.completed 拥有最高优先级，覆盖更早的 delta 与 output_text.done。
        let completed_overrides_all = concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"part\"}\n\n",
            "data: {\"type\":\"response.output_text.done\",\"text\":\"done draft\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"output_text\":\"partial now complete\"}}\n\n",
            "data: [DONE]\n\n",
        );
        assert_eq!(
            extract_responses_stream_optimized_text(completed_overrides_all.as_bytes()).unwrap(),
            "partial now complete"
        );
    }

    #[test]
    fn chat_and_anthropic_json_reject_truncated_or_filtered_responses() {
        let config = ResolvedPromptOptimizationConfig::from_custom(&configured());
        for (reason, expected) in [
            ("length", "finish_reason=length"),
            ("content_filter", "finish_reason=content_filter"),
        ] {
            let body = serde_json::to_vec(&json!({
                "choices": [{
                    "finish_reason": reason,
                    "message": { "content": "半截提示词 sk-test-key" }
                }]
            }))
            .unwrap();
            let error = optimized_text_from_json_body(
                &body,
                "https://relay.test/v1/chat/completions",
                &config,
                OptimizationUpstreamProtocol::OpenAiChatCompletions,
            )
            .unwrap_err();
            assert!(error.contains(expected), "{error}");
            assert!(!error.contains("sk-test-key"), "{error}");
        }
        assert_eq!(
            optimized_text_from_json_body(
                &serde_json::to_vec(&json!({
                    "choices": [{
                        "finish_reason": "stop",
                        "message": { "content": "完整聊天优化结果" }
                    }]
                }))
                .unwrap(),
                "https://relay.test/v1/chat/completions",
                &config,
                OptimizationUpstreamProtocol::OpenAiChatCompletions,
            )
            .unwrap(),
            "完整聊天优化结果"
        );

        for (reason, expected) in [
            ("max_tokens", "stop_reason=max_tokens"),
            (
                "model_context_window_exceeded",
                "stop_reason=model_context_window_exceeded",
            ),
            ("refusal", "stop_reason=refusal"),
            ("pause_turn", "stop_reason=pause_turn"),
        ] {
            let body = serde_json::to_vec(&json!({
                "stop_reason": reason,
                "content": [{ "type": "text", "text": "半截 Anthropic 提示词" }]
            }))
            .unwrap();
            let error = optimized_text_from_json_body(
                &body,
                "https://relay.test/v1/messages",
                &config,
                OptimizationUpstreamProtocol::AnthropicMessages,
            )
            .unwrap_err();
            assert!(error.contains(expected), "{error}");
        }
        for stop_reason in ["end_turn", "stop_sequence"] {
            assert_eq!(
                optimized_text_from_json_body(
                    &serde_json::to_vec(&json!({
                        "stop_reason": stop_reason,
                        "content": [{ "type": "text", "text": "完整 Anthropic 优化结果" }]
                    }))
                    .unwrap(),
                    "https://relay.test/v1/messages",
                    &config,
                    OptimizationUpstreamProtocol::AnthropicMessages,
                )
                .unwrap(),
                "完整 Anthropic 优化结果"
            );
        }
    }

    #[tokio::test]
    async fn quotas_scale_for_large_drafts_and_reject_outputs_exceeding_limit() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        const { assert!(MAX_OUTPUT_CHARS > MAX_INPUT_CHARS) };
        let large_draft = "长".repeat(20_000);
        for (protocol, token_field) in [
            (
                OptimizationUpstreamProtocol::OpenAiResponses,
                "max_output_tokens",
            ),
            (
                OptimizationUpstreamProtocol::OpenAiChatCompletions,
                "max_tokens",
            ),
            (
                OptimizationUpstreamProtocol::AnthropicMessages,
                "max_tokens",
            ),
        ] {
            let scaled = optimization_payload(
                "gpt-test",
                "保持原意",
                &large_draft,
                protocol,
                None,
                None,
                false,
            );
            assert_eq!(scaled[token_field], MAX_SCALED_TOKENS);

            let connectivity = configuration_test_payload("gpt-test", protocol, None, None, false);
            assert_eq!(connectivity[token_field], 16);
        }

        let endpoint = "https://relay.test/v1/responses";
        let config = ResolvedPromptOptimizationConfig::from_custom(&configured());
        let exact_limit = "优".repeat(MAX_OUTPUT_CHARS);
        assert_eq!(
            optimized_text_from_json_body(
                &serde_json::to_vec(&json!({ "output_text": exact_limit })).unwrap(),
                endpoint,
                &config,
                OptimizationUpstreamProtocol::OpenAiResponses,
            )
            .unwrap()
            .chars()
            .count(),
            MAX_OUTPUT_CHARS
        );

        let oversized = "优".repeat(MAX_OUTPUT_CHARS + 1);
        let json_error = optimized_text_from_json_body(
            &serde_json::to_vec(&json!({ "output_text": &oversized })).unwrap(),
            endpoint,
            &config,
            OptimizationUpstreamProtocol::OpenAiResponses,
        )
        .unwrap_err();
        assert!(
            json_error.contains(&MAX_OUTPUT_CHARS.to_string()),
            "{json_error}"
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let sse_body = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({"type": "response.output_text.done", "text": oversized})
        );
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 4096];
            let _ = socket.read(&mut request).await.unwrap();
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                sse_body.len(),
                sse_body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        let mut custom = configured();
        custom.base_url = format!("http://{address}");
        let mut stream_config = ResolvedPromptOptimizationConfig::from_custom(&custom);
        stream_config.response_stream = Some(true);
        let stream_error = optimize_prompt_resolved(&test_client(), &stream_config, "测试")
            .await
            .unwrap_err();
        assert!(
            stream_error.contains(&MAX_OUTPUT_CHARS.to_string()),
            "{stream_error}"
        );
        server.await.unwrap();
    }

    #[test]
    fn responses_json_and_sse_reject_the_same_terminal_failures() {
        let endpoint = "https://relay.test/v1/responses";
        let config = ResolvedPromptOptimizationConfig::from_custom(&configured());
        // 同一份失败结果:普通 JSON 正文与流式事件必须给出相同的判断。
        for (failure, event_type, detail) in [
            (
                json!({
                    "status":"incomplete",
                    "incomplete_details":{"reason":"max_output_tokens"},
                    "output_text":"截断的优化指令"
                }),
                "response.incomplete",
                "max_output_tokens",
            ),
            (
                json!({
                    "status":"failed",
                    "error":{"message":"upstream rejected"},
                    "output_text":"部分优化指令"
                }),
                "response.failed",
                "upstream rejected",
            ),
            (
                json!({"error":{"message":"rate limited"},"output_text":"部分优化指令"}),
                "error",
                "rate limited",
            ),
        ] {
            let json_error = optimized_text_from_json_body(
                &serde_json::to_vec(&failure).unwrap(),
                endpoint,
                &config,
                OptimizationUpstreamProtocol::OpenAiResponses,
            )
            .unwrap_err();
            assert!(json_error.contains(detail), "{json_error}");
            let sse = format!(
                "data: {}\n\n",
                json!({"type":event_type,"response":failure})
            );
            assert_eq!(
                extract_responses_stream_optimized_text(sse.as_bytes()).unwrap_err(),
                detail
            );
        }

        // 缺少 status 的旧响应与明确完成的响应仍然可用。
        assert_eq!(
            optimized_text_from_json_body(
                r#"{"output_text":"旧响应结果"}"#.as_bytes(),
                endpoint,
                &config,
                OptimizationUpstreamProtocol::OpenAiResponses,
            )
            .unwrap(),
            "旧响应结果"
        );
        assert_eq!(
            optimized_text_from_json_body(
                r#"{"status":"completed","output_text":"完成结果"}"#.as_bytes(),
                endpoint,
                &config,
                OptimizationUpstreamProtocol::OpenAiResponses,
            )
            .unwrap(),
            "完成结果"
        );
    }

    #[test]
    fn sanitize_error_hides_the_api_key() {
        assert_eq!(
            sanitize_error("401 unauthorized for sk-test-key", "sk-test-key"),
            "401 unauthorized for ***"
        );
        assert_eq!(sanitize_error("boom", ""), "boom");
    }

    #[test]
    fn resolved_error_hides_provider_header_credentials() {
        let mut request_headers = BTreeMap::new();
        request_headers.insert(
            "Authorization".to_string(),
            "provider-header-secret".to_string(),
        );
        let config = ResolvedPromptOptimizationConfig {
            base_url: "https://provider.example/v1".to_string(),
            api_key: "provider-api-secret".to_string(),
            request_headers,
            response_store: None,
            response_stream: None,
            response_omit_max_output_tokens: false,
            model: "gpt-provider".to_string(),
            upstream_protocol: UPSTREAM_PROTOCOL_OPENAI_RESPONSES.to_string(),
            instruction: String::new(),
        };

        let sanitized = sanitize_resolved_error(
            "provider-api-secret provider-header-secret rejected",
            &config,
        );
        assert_eq!(sanitized, "*** *** rejected");
    }

    #[tokio::test]
    async fn optimize_prompt_validates_before_any_request() {
        let client = test_client();
        let config = configured();

        assert!(
            optimize_prompt(&client, &config, "   ")
                .await
                .unwrap_err()
                .contains("输入")
        );
        assert!(
            optimize_prompt(&client, &config, &"a".repeat(40_000))
                .await
                .unwrap_err()
                .contains("过长")
        );

        let mut no_key = configured();
        no_key.api_key.clear();
        assert!(
            optimize_prompt(&client, &no_key, "你好")
                .await
                .unwrap_err()
                .contains("API Key")
        );

        let mut no_model = configured();
        no_model.model.clear();
        assert!(
            optimize_prompt(&client, &no_model, "你好")
                .await
                .unwrap_err()
                .contains("模型")
        );

        let mut no_base = configured();
        no_base.base_url.clear();
        assert!(
            optimize_prompt(&client, &no_base, "你好")
                .await
                .unwrap_err()
                .contains("配置")
        );
    }

    #[tokio::test]
    async fn optimize_prompt_replaces_text_via_local_server() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            loop {
                let mut chunk = [0_u8; 4096];
                let bytes_read = socket.read(&mut chunk).await.unwrap();
                if bytes_read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..bytes_read]);
                let Some(header_end) = request.windows(4).position(|window| window == b"\r\n\r\n")
                else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&request[..header_end]);
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or_default();
                if request.len() >= header_end + 4 + content_length {
                    break;
                }
            }
            let request = String::from_utf8_lossy(&request);
            assert!(request.starts_with("POST /responses "), "{request}");
            assert!(request.contains("\"input\":"), "{request}");
            assert!(!request.contains("\"messages\""), "{request}");
            let body = r#"{"output_text":"优化后的提示词"}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });

        let mut config = configured();
        config.base_url = format!("http://{address}");
        let client = test_client();
        let result = optimize_prompt(&client, &config, "写个博客").await.unwrap();
        assert_eq!(result, "优化后的提示词");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn resolved_responses_request_uses_provider_headers() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            loop {
                let mut chunk = [0_u8; 4096];
                let bytes_read = socket.read(&mut chunk).await.unwrap();
                if bytes_read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..bytes_read]);
                let Some(header_end) = request.windows(4).position(|window| window == b"\r\n\r\n")
                else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&request[..header_end]);
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or_default();
                if request.len() >= header_end + 4 + content_length {
                    break;
                }
            }
            let request = String::from_utf8_lossy(&request);
            let request_lower = request.to_ascii_lowercase();
            assert!(request.starts_with("POST /v1/responses "));
            assert!(
                request_lower.contains("authorization: custom provider token"),
                "{request}"
            );
            assert!(
                request_lower
                    .contains("x-codex-installation-id: 49a95816-9ead-4f14-b008-1d0cbaa3c328"),
                "{request}"
            );
            assert!(!request_lower.contains("bearer ignored-key"), "{request}");
            assert!(
                request.contains(r#""instructions":"保持原意""#),
                "{request}"
            );
            let (_, body) = request.split_once("\r\n\r\n").unwrap();
            let body: Value = serde_json::from_str(body).unwrap();
            assert!(body["input"].is_array(), "{body}");
            assert_eq!(body["input"][0]["content"][0]["text"], "写个博客");
            assert!(body.get("store").is_none(), "{body}");

            let body = r#"{"output":[{"content":[{"type":"output_text","text":"优化后的响应"}]}]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });

        let mut request_headers = BTreeMap::new();
        request_headers.insert(
            "Authorization".to_string(),
            "Custom Provider Token".to_string(),
        );
        request_headers.insert(
            "x-codex-installation-id".to_string(),
            "49a95816-9ead-4f14-b008-1d0cbaa3c328".to_string(),
        );
        let config = ResolvedPromptOptimizationConfig {
            base_url: format!("http://{address}/v1"),
            api_key: "ignored-key".to_string(),
            request_headers,
            response_store: None,
            response_stream: None,
            response_omit_max_output_tokens: false,
            model: "gpt-responses".to_string(),
            upstream_protocol: UPSTREAM_PROTOCOL_OPENAI_RESPONSES.to_string(),
            instruction: "保持原意".to_string(),
        };
        let result = optimize_prompt_resolved(&test_client(), &config, "写个博客")
            .await
            .unwrap();
        assert_eq!(result, "优化后的响应");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn resolved_official_responses_request_uses_streaming_overrides() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            loop {
                let mut chunk = [0_u8; 4096];
                let bytes_read = socket.read(&mut chunk).await.unwrap();
                if bytes_read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..bytes_read]);
                let Some(header_end) = request.windows(4).position(|window| window == b"\r\n\r\n")
                else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&request[..header_end]);
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or_default();
                if request.len() >= header_end + 4 + content_length {
                    break;
                }
            }
            let request = String::from_utf8_lossy(&request);
            assert!(request.starts_with("POST /v1/responses "), "{request}");
            let request_lower = request.to_ascii_lowercase();
            assert!(
                request_lower.contains("authorization: bearer official-access-token"),
                "{request}"
            );
            assert!(
                request_lower.contains("chatgpt-account-id: account-123"),
                "{request}"
            );
            let (_, body) = request.split_once("\r\n\r\n").unwrap();
            let body: Value = serde_json::from_str(body).unwrap();
            assert_eq!(body["store"], false);
            assert_eq!(body["stream"], true);
            assert!(body.get("max_output_tokens").is_none(), "{body}");

            let body = concat!(
                "event: response.output_text.delta\n",
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"官方\"}\n\n",
                "event: response.output_text.delta\n",
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"优化\"}\n\n",
                "data: [DONE]\n\n"
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });

        let mut request_headers = BTreeMap::new();
        request_headers.insert(
            "Authorization".to_string(),
            "Bearer official-access-token".to_string(),
        );
        request_headers.insert("chatgpt-account-id".to_string(), "account-123".to_string());
        let config = ResolvedPromptOptimizationConfig {
            base_url: format!("http://{address}/v1"),
            api_key: String::new(),
            request_headers,
            response_store: Some(false),
            response_stream: Some(true),
            response_omit_max_output_tokens: true,
            model: "gpt-official".to_string(),
            upstream_protocol: UPSTREAM_PROTOCOL_OPENAI_RESPONSES.to_string(),
            instruction: "保持原意".to_string(),
        };
        let result = optimize_prompt_resolved(&test_client(), &config, "写个博客")
            .await
            .unwrap();
        assert_eq!(result, "官方优化");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn streamed_responses_request_accepts_a_bom_prefixed_plain_json_body() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            loop {
                let mut chunk = [0_u8; 4096];
                let bytes_read = socket.read(&mut chunk).await.unwrap();
                if bytes_read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..bytes_read]);
                let Some(header_end) = request.windows(4).position(|window| window == b"\r\n\r\n")
                else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&request[..header_end]);
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or_default();
                if request.len() >= header_end + 4 + content_length {
                    break;
                }
            }
            let request = String::from_utf8_lossy(&request);
            assert!(request.contains(r#""stream":true"#), "{request}");
            let body = "\u{feff}{\"output_text\":\"忽略流式的正文\"}";
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });

        let mut config = configured();
        config.base_url = format!("http://{address}");
        let mut resolved = ResolvedPromptOptimizationConfig::from_custom(&config);
        resolved.response_stream = Some(true);
        let result = optimize_prompt_resolved(&test_client(), &resolved, "写个博客")
            .await
            .unwrap();
        assert_eq!(result, "忽略流式的正文");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn empty_output_response_reports_the_billed_tokens_and_endpoint() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 8192];
            let _ = socket.read(&mut request).await.unwrap();
            let body = r#"{"status":"completed","output":[],"usage":{"output_tokens":538}}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });

        let mut config = configured();
        config.base_url = format!("http://{address}");
        let error = optimize_prompt(&test_client(), &config, "写个博客")
            .await
            .unwrap_err();
        assert!(error.contains("缺少优化结果"), "{error}");
        assert!(error.contains("output 为空"), "{error}");
        assert!(error.contains("538"), "{error}");
        assert!(error.contains("/responses"), "{error}");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn optimize_prompt_reports_upstream_error_without_the_key() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 8192];
            let _ = socket.read(&mut request).await.unwrap();
            let body = r#"{"error":{"message":"invalid api key sk-test-key"}}"#;
            let response = format!(
                "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });

        let mut config = configured();
        config.base_url = format!("http://{address}");
        let client = test_client();
        let error = optimize_prompt(&client, &config, "你好").await.unwrap_err();
        assert!(error.contains("401"), "{error}");
        assert!(!error.contains("sk-test-key"), "{error}");
        assert!(error.contains("***"), "{error}");
        server.await.unwrap();
    }
}
