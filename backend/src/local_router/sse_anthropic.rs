use super::*;

#[cfg(test)]
pub(crate) fn anthropic_message_to_responses_body(
    message: &Value,
    fallback_model: &str,
) -> Result<Value> {
    let tool_bridge = ResponsesToolBridge::default();
    anthropic_message_to_responses_body_with_tool_bridge(message, fallback_model, &tool_bridge)
}

#[cfg(test)]
pub(crate) fn anthropic_message_to_responses_body_with_tool_bridge(
    message: &Value,
    fallback_model: &str,
    tool_bridge: &ResponsesToolBridge,
) -> Result<Value> {
    convert_anthropic_message(
        message,
        fallback_model,
        tool_bridge,
        AnthropicInputTokens::Uncached,
    )
}

pub(crate) fn anthropic_incomplete_reason(stop_reason: Option<&str>) -> Option<&'static str> {
    match stop_reason {
        Some("max_tokens" | "model_context_window_exceeded" | "pause_turn") => {
            Some("max_output_tokens")
        }
        Some("refusal") => Some("content_filter"),
        _ => None,
    }
}

/// 转换上游消息，并按该线路已观察到的用量口径换算输入 Token。
pub(crate) fn anthropic_message_to_route_responses_body(
    message: &Value,
    fallback_model: &str,
    tool_bridge: &ResponsesToolBridge,
    route: &RouteTarget,
) -> Result<Value> {
    let input_tokens = message
        .get("usage")
        .filter(|usage| anthropic_usage_has_token_counts(usage))
        .map(|usage| observe_anthropic_input_tokens(route, usage))
        .unwrap_or(AnthropicInputTokens::Uncached);
    convert_anthropic_message(message, fallback_model, tool_bridge, input_tokens)
}

fn flush_anthropic_message_content(message_content: &mut Vec<Value>, output: &mut Vec<Value>) {
    if !message_content.is_empty() {
        output.push(json!({
            "id":format!("msg_codey_{}", Uuid::new_v4()),
            "type":"message",
            "status":"completed",
            "role":"assistant",
            "content":std::mem::take(message_content),
        }));
    }
}

fn convert_anthropic_message(
    message: &Value,
    fallback_model: &str,
    tool_bridge: &ResponsesToolBridge,
    input_tokens: AnthropicInputTokens,
) -> Result<Value> {
    check_context_length_error(message)?;
    if message.get("type").and_then(Value::as_str) == Some("error") {
        let detail = message
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("未知错误");
        anyhow::bail!("Anthropic Messages 返回错误：{detail}");
    }
    let content = message
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("Anthropic message 缺少 content 数组"))?;
    let mut output = Vec::new();
    let mut message_content = Vec::new();
    let mut output_text_parts = Vec::new();
    for block in content {
        let block_type = block
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("Anthropic content block 缺少 type"))?;
        match block_type {
            "text" => {
                let text = block
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow::anyhow!("Anthropic text block 缺少 text"))?;
                output_text_parts.push(text.to_string());
                message_content.push(json!({
                    "type":"output_text",
                    "text":text,
                    "annotations":[],
                }));
            }
            "refusal" => {
                let refusal = block
                    .get("refusal")
                    .or_else(|| block.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                message_content.push(json!({"type":"refusal","refusal":refusal}));
            }
            "tool_use" => {
                flush_anthropic_message_content(&mut message_content, &mut output);
                let call_id = block
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| anyhow::anyhow!("Anthropic tool_use 缺少 id"))?;
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| anyhow::anyhow!("Anthropic tool_use 缺少 name"))?;
                let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                if !input.is_object() {
                    anyhow::bail!("Anthropic tool_use.input 必须是 JSON 对象");
                }
                let tool_name = tool_bridge.restore_upstream_name(name)?;
                let arguments = serde_json::to_string(&input)
                    .context("序列化 Anthropic tool_use.input 失败")?;
                output.push(responses_tool_call_item_from_upstream_arguments(
                    &tool_name,
                    call_id.to_string(),
                    arguments,
                    "completed",
                    "Anthropic custom tool_use.input",
                )?);
            }
            // Raw chain-of-thought must not be surfaced as assistant text.
            // Signature/redacted blocks are provider state and have no safe
            // stateless Responses representation.
            "thinking" | "redacted_thinking" => {}
            other => {
                anyhow::bail!("Anthropic content block 类型 {other} 不能转换为 Responses output")
            }
        }
    }
    flush_anthropic_message_content(&mut message_content, &mut output);
    if output.is_empty() {
        output.push(json!({
            "id":format!("msg_codey_{}", Uuid::new_v4()),
            "type":"message",
            "status":"completed",
            "role":"assistant",
            "content":[{"type":"output_text","text":"","annotations":[]}],
        }));
    }
    let stop_reason = message.get("stop_reason").and_then(Value::as_str);
    let incomplete_reason = anthropic_incomplete_reason(stop_reason);
    let status = if incomplete_reason.is_some() {
        "incomplete"
    } else {
        "completed"
    };
    let model = message
        .get("model")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback_model);
    let mut responses = json!({
        "id":format!("resp_codey_{}", Uuid::new_v4()),
        "object":"response",
        "created_at":current_unix_timestamp(),
        "status":status,
        "model":model,
        "output":output,
        "output_text":output_text_parts.join(""),
        "error":Value::Null,
        "incomplete_details":incomplete_reason.map(|reason| json!({"reason":reason})),
    });
    if let Some(usage) = message
        .get("usage")
        .and_then(|usage| anthropic_usage_to_responses_usage(usage, input_tokens))
    {
        responses
            .as_object_mut()
            .expect("Responses wrapper must be an object")
            .insert("usage".to_string(), usage);
    }
    Ok(responses)
}

/// Anthropic 规定 `input_tokens` 只含未命中缓存的部分；部分 OpenAI 转
/// Anthropic 的中继沿用 OpenAI 口径，把缓存读写也算进 `input_tokens`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AnthropicInputTokens {
    Uncached,
    IncludesCache,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AnthropicInputTokensEvidence {
    #[default]
    Unknown,
    /// 缓存读取接近但从未超过 `input_tokens` 的次数。
    Suspected(u8),
    Uncached,
    IncludesCache,
}

/// 连续出现这么多次高比例缓存读取且从未超过 `input_tokens`，才认定线路
/// 使用含缓存口径；标准口径在缓存命中稳定后，读取量很快就会超过未缓存部分。
const ANTHROPIC_INCLUSIVE_USAGE_SAMPLES: u8 = 3;
const ANTHROPIC_USAGE_EVIDENCE_ROUTES: usize = 256;

static ANTHROPIC_INPUT_TOKENS_EVIDENCE: std::sync::LazyLock<
    Mutex<HashMap<String, AnthropicInputTokensEvidence>>,
> = std::sync::LazyLock::new(Default::default);

fn anthropic_usage_count(usage: &Value, field: &str) -> u64 {
    usage.get(field).and_then(Value::as_u64).unwrap_or(0)
}

fn is_official_anthropic_upstream(url: Option<&str>) -> bool {
    let Some(url) = url.and_then(|raw| reqwest::Url::parse(raw).ok()) else {
        return false;
    };
    url.host_str()
        .is_some_and(|host| host.eq_ignore_ascii_case("api.anthropic.com"))
}

/// 记录一次上游用量并返回本次应采用的口径。官方 `api.anthropic.com` 始终遵循标准
/// 未含缓存口径；缓存读取+写入超过 `input_tokens` 只可能是标准口径并立即生效；
/// 含缓存口径只能由第三方中继的多次样本推断，推断前按 Anthropic 规范计算。
pub(crate) fn observe_anthropic_input_tokens(
    route: &RouteTarget,
    usage: &Value,
) -> AnthropicInputTokens {
    if is_official_anthropic_upstream(route.upstream_url.as_deref().ok()) {
        return AnthropicInputTokens::Uncached;
    }
    let key = format!(
        "{}\0{}",
        route.provider_id,
        route.upstream_url.as_deref().unwrap_or_default()
    );
    let mut evidence = ANTHROPIC_INPUT_TOKENS_EVIDENCE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !evidence.contains_key(&key)
        && evidence.len() >= ANTHROPIC_USAGE_EVIDENCE_ROUTES
        && let Some(evict_key) = evidence.keys().next().cloned()
    {
        evidence.remove(&evict_key);
    }
    let input = anthropic_usage_count(usage, "input_tokens");
    let cache_read = anthropic_usage_count(usage, "cache_read_input_tokens");
    let cache_creation = anthropic_usage_count(usage, "cache_creation_input_tokens");
    let state = evidence.entry(key).or_default();
    if cache_read.saturating_add(cache_creation) > input {
        *state = AnthropicInputTokensEvidence::Uncached;
    } else {
        *state = next_anthropic_input_tokens_evidence(*state, input, cache_read);
    }
    if *state == AnthropicInputTokensEvidence::IncludesCache {
        AnthropicInputTokens::IncludesCache
    } else {
        AnthropicInputTokens::Uncached
    }
}

fn next_anthropic_input_tokens_evidence(
    state: AnthropicInputTokensEvidence,
    input: u64,
    cache_read: u64,
) -> AnthropicInputTokensEvidence {
    use AnthropicInputTokensEvidence::*;
    if cache_read == 0 {
        return state;
    }
    if cache_read > input {
        return Uncached;
    }
    match state {
        Uncached | IncludesCache => state,
        // 读取量达到 input_tokens 的 80% 以上：标准口径下这相当于命中率
        // 44%–50%，在持续续写的对话里很少连续出现。
        _ if cache_read.saturating_mul(5) < input.saturating_mul(4) => state,
        Unknown => Suspected(1),
        Suspected(count) if count + 1 >= ANTHROPIC_INCLUSIVE_USAGE_SAMPLES => IncludesCache,
        Suspected(count) => Suspected(count + 1),
    }
}

fn anthropic_usage_has_token_counts(usage: &Value) -> bool {
    let Some(object) = usage.as_object() else {
        return false;
    };
    [
        "input_tokens",
        "output_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
    ]
    .iter()
    .any(|field| object.get(*field).and_then(Value::as_u64).is_some())
}

pub(crate) fn anthropic_usage_to_responses_usage(
    usage: &Value,
    semantics: AnthropicInputTokens,
) -> Option<Value> {
    if !anthropic_usage_has_token_counts(usage) {
        return None;
    }
    let reported_input_tokens = anthropic_usage_count(usage, "input_tokens");
    let cache_creation_tokens = usage
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64);
    let cached_tokens = anthropic_usage_count(usage, "cache_read_input_tokens");
    let input_tokens = match semantics {
        AnthropicInputTokens::Uncached => reported_input_tokens
            .saturating_add(cache_creation_tokens.unwrap_or(0))
            .saturating_add(cached_tokens),
        AnthropicInputTokens::IncludesCache => reported_input_tokens,
    };
    let output_tokens = usage
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let mut input_details = json!({"cached_tokens": cached_tokens});
    if let Some(writes) = cache_creation_tokens {
        input_details["cache_write_tokens"] = json!(writes);
    }
    Some(json!({
        "input_tokens":input_tokens,
        "input_tokens_details":input_details,
        "output_tokens":output_tokens,
        "output_tokens_details":{"reasoning_tokens":0},
        "total_tokens":input_tokens.saturating_add(output_tokens),
    }))
}

#[derive(Debug, Default)]
pub(crate) struct AnthropicSseBlock {
    pub(crate) block_type: String,
    pub(crate) text: String,
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) input: Option<Value>,
    pub(crate) partial_json: String,
}

#[derive(Debug)]
pub(crate) struct AnthropicSseAccumulator {
    retain_text: bool,
    pub(crate) id: String,
    pub(crate) model: String,
    pub(crate) blocks: BTreeMap<usize, AnthropicSseBlock>,
    pub(crate) stop_reason: Option<String>,
    pub(crate) usage: serde_json::Map<String, Value>,
    pub(crate) stopped: bool,
}

impl AnthropicSseAccumulator {
    pub(crate) fn new(model: &str) -> Self {
        Self {
            retain_text: true,
            id: format!("msg_codey_{}", Uuid::new_v4()),
            model: model.to_string(),
            blocks: BTreeMap::new(),
            stop_reason: None,
            usage: serde_json::Map::new(),
            stopped: false,
        }
    }

    pub(crate) fn for_streaming(model: &str) -> Self {
        Self {
            retain_text: false,
            ..Self::new(model)
        }
    }

    pub(crate) fn ingest(&mut self, event: &Value) -> Result<()> {
        check_upstream_stream_failure(event)?;
        let event_type = event
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("Anthropic SSE 事件缺少 type"))?;
        match event_type {
            "ping" => {}
            "message_start" => {
                let message = event
                    .get("message")
                    .and_then(Value::as_object)
                    .ok_or_else(|| anyhow::anyhow!("message_start 缺少 message"))?;
                if let Some(id) = message
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                {
                    self.id = id.to_string();
                }
                if let Some(model) = message
                    .get("model")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                {
                    self.model = model.to_string();
                }
                if let Some(usage) = message.get("usage").and_then(Value::as_object) {
                    for (key, value) in usage {
                        if !value.is_null() {
                            self.usage.insert(key.clone(), value.clone());
                        }
                    }
                }
                if let Some(content) = message.get("content").and_then(Value::as_array) {
                    for (index, block) in content.iter().enumerate() {
                        self.blocks.insert(
                            index,
                            anthropic_sse_block_from_value(block, self.retain_text)?,
                        );
                    }
                }
            }
            "content_block_start" => {
                let index = anthropic_sse_index(event)?;
                let block = event
                    .get("content_block")
                    .ok_or_else(|| anyhow::anyhow!("content_block_start 缺少 content_block"))?;
                self.blocks.insert(
                    index,
                    anthropic_sse_block_from_value(block, self.retain_text)?,
                );
            }
            "content_block_delta" => {
                let index = anthropic_sse_index(event)?;
                let delta = event
                    .get("delta")
                    .and_then(Value::as_object)
                    .ok_or_else(|| anyhow::anyhow!("content_block_delta 缺少 delta"))?;
                let delta_type = delta
                    .get("type")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow::anyhow!("Anthropic content delta 缺少 type"))?;
                let block = self.blocks.entry(index).or_default();
                match delta_type {
                    "text_delta" => {
                        if block.block_type.is_empty() {
                            block.block_type = "text".to_string();
                        }
                        if self.retain_text {
                            block.text.push_str(
                                delta
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default(),
                            );
                        }
                    }
                    "input_json_delta" => {
                        if block.block_type.is_empty() {
                            block.block_type = "tool_use".to_string();
                        }
                        block.partial_json.push_str(
                            delta
                                .get("partial_json")
                                .and_then(Value::as_str)
                                .unwrap_or_default(),
                        );
                    }
                    "thinking_delta" => {
                        if block.block_type.is_empty() {
                            block.block_type = "thinking".to_string();
                        }
                        if self.retain_text {
                            block.text.push_str(
                                delta
                                    .get("thinking")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default(),
                            );
                        }
                    }
                    "signature_delta" | "citations_delta" => {}
                    other => anyhow::bail!("不支持的 Anthropic content delta 类型 {other}"),
                }
            }
            "content_block_stop" => {}
            "message_delta" => {
                if let Some(stop_reason) = event
                    .get("delta")
                    .and_then(|delta| delta.get("stop_reason"))
                    .and_then(Value::as_str)
                {
                    self.stop_reason = Some(stop_reason.to_string());
                }
                if let Some(usage) = event.get("usage").and_then(Value::as_object) {
                    for (key, value) in usage {
                        if !value.is_null() {
                            self.usage.insert(key.clone(), value.clone());
                        }
                    }
                }
            }
            "message_stop" => self.stopped = true,
            other => anyhow::bail!("不支持的 Anthropic SSE 事件类型 {other}"),
        }
        Ok(())
    }

    pub(crate) fn finish_streaming(
        self,
        route: &RouteTarget,
        tool_bridge: &ResponsesToolBridge,
    ) -> Result<(String, Option<Value>, Option<&'static str>)> {
        if !self.stopped
            && self
                .stop_reason
                .as_deref()
                .is_none_or(|reason| reason.trim().is_empty())
        {
            anyhow::bail!("Anthropic Messages SSE 在结束事件或 stop_reason 前断开");
        }
        for block in self.blocks.into_values() {
            match block.block_type.as_str() {
                "text" | "refusal" | "thinking" | "redacted_thinking" => {}
                "tool_use" => {
                    if block.id.is_empty() || block.name.is_empty() {
                        anyhow::bail!("Anthropic 流式 tool_use 缺少 id 或 name");
                    }
                    if block.partial_json.trim().is_empty() {
                        if let Some(input) = &block.input
                            && !input.is_object()
                        {
                            anyhow::bail!("Anthropic 流式 tool_use.input 必须是 JSON 对象");
                        }
                    } else {
                        let parsed = serde_json::from_str::<Value>(&block.partial_json)
                            .context("Anthropic 流式 tool_use 参数不是有效 JSON")?;
                        if !parsed.is_object() {
                            anyhow::bail!("Anthropic 流式 tool_use.input 必须是 JSON 对象");
                        }
                    }
                    let _ = tool_bridge.restore_upstream_name(&block.name)?;
                }
                other => anyhow::bail!("不支持的 Anthropic content block 类型 {other}"),
            }
        }
        let incomplete_reason = anthropic_incomplete_reason(self.stop_reason.as_deref());
        let raw_usage = Value::Object(self.usage);
        let usage = anthropic_usage_has_token_counts(&raw_usage).then(|| {
            let input_tokens = observe_anthropic_input_tokens(route, &raw_usage);
            anthropic_usage_to_responses_usage(&raw_usage, input_tokens)
                .expect("token count presence already checked")
        });
        Ok((self.model, usage, incomplete_reason))
    }

    pub(crate) fn into_message(self) -> Result<Value> {
        if !self.stopped
            && self
                .stop_reason
                .as_deref()
                .is_none_or(|reason| reason.trim().is_empty())
        {
            anyhow::bail!("Anthropic Messages SSE 在结束事件或 stop_reason 前断开");
        }
        let content = self
            .blocks
            .into_values()
            .map(anthropic_sse_block_into_value)
            .collect::<Result<Vec<_>>>()?;
        Ok(json!({
            "id":self.id,
            "type":"message",
            "role":"assistant",
            "model":self.model,
            "content":content,
            "stop_reason":self.stop_reason,
            "usage":Value::Object(self.usage),
        }))
    }
}

pub(crate) fn anthropic_sse_index(event: &Value) -> Result<usize> {
    event
        .get("index")
        .and_then(Value::as_u64)
        .and_then(|index| usize::try_from(index).ok())
        .ok_or_else(|| anyhow::anyhow!("Anthropic SSE 事件缺少有效 index"))
}

fn anthropic_sse_block_from_value(block: &Value, retain_text: bool) -> Result<AnthropicSseBlock> {
    let block_type = block
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("Anthropic content block 缺少 type"))?;
    Ok(AnthropicSseBlock {
        block_type: block_type.to_string(),
        text: if retain_text {
            block
                .get("text")
                .or_else(|| block.get("thinking"))
                .or_else(|| block.get("refusal"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        } else {
            String::new()
        },
        id: block
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        name: block
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        input: block.get("input").cloned(),
        partial_json: String::new(),
    })
}

pub(crate) fn anthropic_sse_block_into_value(block: AnthropicSseBlock) -> Result<Value> {
    match block.block_type.as_str() {
        "text" => Ok(json!({"type":"text","text":block.text})),
        "refusal" => Ok(json!({"type":"refusal","refusal":block.text})),
        "thinking" | "redacted_thinking" => {
            Ok(json!({"type":block.block_type,"thinking":block.text}))
        }
        "tool_use" => {
            if block.id.is_empty() || block.name.is_empty() {
                anyhow::bail!("Anthropic 流式 tool_use 缺少 id 或 name");
            }
            let input = if block.partial_json.trim().is_empty() {
                block.input.unwrap_or_else(|| json!({}))
            } else {
                serde_json::from_str::<Value>(&block.partial_json)
                    .context("Anthropic 流式 tool_use 参数不是有效 JSON")?
            };
            if !input.is_object() {
                anyhow::bail!("Anthropic 流式 tool_use.input 必须是 JSON 对象");
            }
            Ok(json!({
                "type":"tool_use",
                "id":block.id,
                "name":block.name,
                "input":input,
            }))
        }
        other => anyhow::bail!("不支持的 Anthropic content block 类型 {other}"),
    }
}

pub(crate) async fn collect_anthropic_message_sse(
    prepared: &mut PreparedUpstreamResponse,
    model: &str,
    probe: Option<&RouteRequestLogProbe>,
) -> Result<Value> {
    let mut accumulator = AnthropicSseAccumulator::new(model);
    collect_sse_frames(prepared, &mut accumulator, probe).await?;
    accumulator.into_message()
}

pub(crate) fn parse_anthropic_message_sse_bytes(bytes: &[u8], model: &str) -> Result<Value> {
    let mut accumulator = AnthropicSseAccumulator::new(model);
    parse_sse_frames(bytes, &mut accumulator)?;
    accumulator.into_message()
}

pub(crate) async fn stream_anthropic_messages_as_responses<D>(
    downstream: &mut D,
    mut prepared: PreparedUpstreamResponse,
    model: &str,
    route: &RouteTarget,
    tool_bridge: &ResponsesToolBridge,
) -> Result<()>
where
    D: ResponsesDownstream + ?Sized,
{
    let mut output = ResponsesSseState::new(model, tool_bridge);
    let retry_advice = prepared.retry_advice.clone();
    prepared.retained.get_or_insert_with(Default::default);
    output.start(downstream).await?;
    let mut accumulator = AnthropicSseAccumulator::for_streaming(model);
    let request_log_probe = downstream.request_log_probe().cloned();
    let result: Result<()> = async {
        let mut buffer = Vec::new();
        let mut cursor = SseCursor::default();
        while let Some(chunk) = await_upstream(
            downstream,
            read_prepared_upstream_chunk(
                &mut prepared,
                "读取 Anthropic Messages SSE 流失败",
                request_log_probe.as_ref(),
            ),
        )
        .await??
        {
            compact_sse_buffer(&mut buffer, &mut cursor);
            buffer.extend_from_slice(&chunk);
            ensure_sse_buffer_within_limit(&buffer, cursor.consumed)?;
            while let Some(frame) = take_next_sse_frame(&buffer, &mut cursor) {
                let Some(data) = sse_frame_data(frame)? else {
                    continue;
                };
                let event = serde_json::from_str::<Value>(&data)
                    .context("Anthropic Messages SSE data 不是有效 JSON")?;
                accumulator.ingest(&event)?;
                emit_anthropic_stream_event(&mut output, downstream, &event).await?;
            }
            if accumulator.stopped {
                break;
            }
        }
        if !accumulator.stopped
            && !buffer[cursor.consumed..]
                .iter()
                .all(u8::is_ascii_whitespace)
            && let Some(data) = sse_frame_data(&buffer[cursor.consumed..])?
        {
            let event = serde_json::from_str::<Value>(&data)
                .context("Anthropic Messages SSE 末尾 data 不是有效 JSON")?;
            accumulator.ingest(&event)?;
            emit_anthropic_stream_event(&mut output, downstream, &event).await?;
        }
        let (upstream_model, usage, incomplete_reason) =
            accumulator.finish_streaming(route, tool_bridge)?;
        if let Some(probe) = request_log_probe.as_ref()
            && !upstream_model.is_empty()
        {
            probe.observe_upstream_response_model(&upstream_model);
        }
        if output.output_order.is_empty() && output.tools.is_empty() {
            let events = output.ensure_message()?;
            output.write_events(downstream, events).await?;
        }
        output.finish(downstream, usage, incomplete_reason).await
    }
    .await;
    if let Err(error) = result {
        if error.is::<DownstreamClosed>() {
            return Err(error);
        }
        observe_upstream_stream_error(request_log_probe.as_ref(), &error, route);
        let failure = streaming_response_failure(&error, route, retry_advice);
        let _ = output
            .fail_with_error(
                downstream,
                failure.normalized_event()["response"]["error"].clone(),
            )
            .await;
        return Err(error);
    }
    Ok(())
}

pub(crate) async fn emit_anthropic_stream_event<D>(
    output: &mut ResponsesSseState<'_>,
    downstream: &mut D,
    event: &Value,
) -> Result<()>
where
    D: ResponsesDownstream + ?Sized,
{
    check_upstream_stream_failure(event)?;
    let event_type = event
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("Anthropic SSE 事件缺少 type"))?;
    match event_type {
        "message_start" => {
            if let Some(content) = event
                .get("message")
                .and_then(|message| message.get("content"))
                .and_then(Value::as_array)
            {
                for (index, block) in content.iter().enumerate() {
                    emit_anthropic_stream_block_start(output, downstream, index, block).await?;
                }
            }
        }
        "content_block_start" => {
            let index = anthropic_sse_index(event)?;
            let block = event
                .get("content_block")
                .ok_or_else(|| anyhow::anyhow!("content_block_start 缺少 content_block"))?;
            emit_anthropic_stream_block_start(output, downstream, index, block).await?;
        }
        "content_block_delta" => {
            let index = anthropic_sse_index(event)?;
            let delta = event
                .get("delta")
                .and_then(Value::as_object)
                .ok_or_else(|| anyhow::anyhow!("content_block_delta 缺少 delta"))?;
            match delta.get("type").and_then(Value::as_str) {
                Some("text_delta") => {
                    output
                        .emit_text_delta(
                            downstream,
                            delta
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or_default(),
                        )
                        .await?
                }
                Some("input_json_delta") => {
                    output
                        .emit_tool_delta(
                            downstream,
                            index,
                            None,
                            None,
                            delta.get("partial_json").and_then(Value::as_str),
                            None,
                            false,
                        )
                        .await?
                }
                Some("thinking_delta" | "signature_delta" | "citations_delta") => {}
                Some(other) => anyhow::bail!("不支持的 Anthropic content delta 类型 {other}"),
                None => anyhow::bail!("Anthropic content delta 缺少 type"),
            }
        }
        "content_block_stop" => {
            if let Ok(index) = anthropic_sse_index(event) {
                output.finish_tool_block(downstream, index).await?;
            }
        }
        "ping" | "message_delta" | "message_stop" => {}
        other => anyhow::bail!("不支持的 Anthropic SSE 事件类型 {other}"),
    }
    Ok(())
}

async fn emit_anthropic_stream_block_start<D>(
    output: &mut ResponsesSseState<'_>,
    downstream: &mut D,
    index: usize,
    block: &Value,
) -> Result<()>
where
    D: ResponsesDownstream + ?Sized,
{
    let block_type = block
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("Anthropic content block 缺少 type"))?;
    match block_type {
        "text" => {
            output
                .emit_text_delta(
                    downstream,
                    block
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                )
                .await
        }
        "refusal" => {
            output
                .emit_refusal_delta(
                    downstream,
                    block
                        .get("refusal")
                        .or_else(|| block.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                )
                .await
        }
        "tool_use" => {
            let fallback_arguments = block
                .get("input")
                .map(serde_json::to_string)
                .transpose()
                .context("序列化 Anthropic tool_use.input 失败")?;
            let name = block.get("name").and_then(Value::as_str);
            output
                .emit_tool_delta(
                    downstream,
                    index,
                    block.get("id").and_then(Value::as_str),
                    name,
                    None,
                    fallback_arguments,
                    name.is_some_and(|value| !value.is_empty()),
                )
                .await
        }
        "thinking" | "redacted_thinking" => Ok(()),
        other => anyhow::bail!("不支持的 Anthropic content block 类型 {other}"),
    }
}

pub(crate) fn ensure_sse_buffer_within_limit(buffer: &[u8], cursor: usize) -> Result<()> {
    if buffer.len().saturating_sub(cursor) > MAX_UPSTREAM_SSE_BUFFER_BYTES {
        anyhow::bail!("上游 SSE 单帧超过 Codey 安全上限");
    }
    Ok(())
}

pub(crate) fn streaming_failure_message(
    error: &anyhow::Error,
    route: &RouteTarget,
) -> (&'static str, String) {
    if error.is::<ContextLengthExceeded>() {
        (CONTEXT_LENGTH_EXCEEDED, ContextLengthExceeded.to_string())
    } else if error.downcast_ref::<UpstreamReadIdleTimeout>().is_some() {
        (
            "upstream_idle_timeout",
            format!(
                "线路「{}」的上游流长时间没有返回新数据",
                route_display_name(route)
            ),
        )
    } else if is_upstream_timeout_error(error) {
        (
            "upstream_timeout",
            format!(
                "线路「{}」的上游响应超过等待期限",
                route_display_name(route)
            ),
        )
    } else {
        (
            "upstream_stream_error",
            format!(
                "线路「{}」返回了无法继续处理的流式响应",
                route_display_name(route)
            ),
        )
    }
}

pub(crate) fn chat_message_content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| {
                part.as_object().and_then(|object| {
                    object
                        .get("text")
                        .or_else(|| object.get("content"))
                        .and_then(Value::as_str)
                })
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

pub(crate) fn normalize_chat_annotation(annotation: &Value) -> Option<Value> {
    let object = annotation.as_object()?;
    let kind = object.get("type").and_then(Value::as_str).or_else(|| {
        object
            .contains_key("url_citation")
            .then_some("url_citation")
    })?;
    if kind == "url_citation" {
        let nested = object.get("url_citation").and_then(Value::as_object);
        let field = |name: &str| {
            nested
                .and_then(|inner| inner.get(name))
                .or_else(|| object.get(name))
        };
        let url = field("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|url| !url.is_empty())?;
        let start_index = field("start_index").and_then(Value::as_u64)?;
        let end_index = field("end_index").and_then(Value::as_u64)?;
        let title = field("title").and_then(Value::as_str).unwrap_or_default();
        return Some(json!({
            "type": "url_citation",
            "url": url,
            "title": title,
            "start_index": start_index,
            "end_index": end_index,
        }));
    }
    (!kind.trim().is_empty()).then(|| annotation.clone())
}

pub(crate) fn chat_message_annotations(message: &serde_json::Map<String, Value>) -> Value {
    let annotations = message
        .get("annotations")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(normalize_chat_annotation)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Value::Array(annotations)
}

#[cfg(test)]
mod input_tokens_semantics_tests {
    use super::*;
    use crate::local_router::tests::router_config;

    fn route(upstream: &str) -> RouteTarget {
        let (config, provider, _) = router_config(upstream.into());
        RouterSnapshot::from_config(&config).routes[&provider]
            .as_ref()
            .clone()
    }

    fn usage(input: u64, cache_read: u64) -> Value {
        json!({"input_tokens":input,"cache_read_input_tokens":cache_read,"output_tokens":1})
    }

    #[test]
    fn relay_counting_cache_inside_input_is_learned_after_repeated_high_hits() {
        // obu 中继实测：DeepSeek 经 OpenAI 转 Anthropic 后，缓存读取始终
        // 不超过 input_tokens，且命中率接近 100%。
        let route = route("http://127.0.0.1:9/inclusive-relay/v1");
        let samples = [(104_878, 51_712), (106_557, 53_120), (107_075, 53_376)];
        let observed: Vec<_> = samples
            .iter()
            .map(|(input, read)| observe_anthropic_input_tokens(&route, &usage(*input, *read)))
            .collect();
        assert_eq!(
            observed,
            [
                AnthropicInputTokens::Uncached,
                AnthropicInputTokens::Uncached,
                AnthropicInputTokens::Uncached,
            ],
            "51% of input is no evidence of the inclusive form"
        );
        let samples = [(108_402, 107_000), (108_968, 108_000), (112_079, 110_000)];
        let observed: Vec<_> = samples
            .iter()
            .map(|(input, read)| observe_anthropic_input_tokens(&route, &usage(*input, *read)))
            .collect();
        assert_eq!(
            observed,
            [
                AnthropicInputTokens::Uncached,
                AnthropicInputTokens::Uncached,
                AnthropicInputTokens::IncludesCache,
            ]
        );
        let converted = anthropic_usage_to_responses_usage(
            &usage(112_079, 110_000),
            AnthropicInputTokens::IncludesCache,
        )
        .unwrap();
        assert_eq!(converted["input_tokens"], 112_079);
        assert_eq!(converted["input_tokens_details"]["cached_tokens"], 110_000);
        assert_eq!(converted["total_tokens"], 112_080);
    }

    #[test]
    fn a_read_larger_than_input_proves_anthropic_semantics_for_good() {
        let route = route("http://127.0.0.1:9/anthropic/v1");
        for _ in 0..2 {
            observe_anthropic_input_tokens(&route, &usage(10_000, 9_500));
        }
        assert_eq!(
            observe_anthropic_input_tokens(&route, &usage(800, 40_000)),
            AnthropicInputTokens::Uncached
        );
        for _ in 0..5 {
            assert_eq!(
                observe_anthropic_input_tokens(&route, &usage(10_000, 9_500)),
                AnthropicInputTokens::Uncached
            );
        }
        let converted =
            anthropic_usage_to_responses_usage(&usage(800, 40_000), AnthropicInputTokens::Uncached)
                .unwrap();
        assert_eq!(converted["input_tokens"], 40_800);
    }

    #[test]
    fn inclusive_routes_switch_back_when_the_upstream_changes_its_form() {
        use AnthropicInputTokensEvidence::*;
        let mut state = Unknown;
        for _ in 0..ANTHROPIC_INCLUSIVE_USAGE_SAMPLES {
            state = next_anthropic_input_tokens_evidence(state, 1_000, 900);
        }
        assert_eq!(state, IncludesCache);
        assert_eq!(
            next_anthropic_input_tokens_evidence(state, 1_000, 0),
            IncludesCache
        );
        assert_eq!(
            next_anthropic_input_tokens_evidence(state, 100, 900),
            Uncached
        );
        assert_eq!(
            next_anthropic_input_tokens_evidence(Unknown, 1_000, 0),
            Unknown
        );
        assert_eq!(
            next_anthropic_input_tokens_evidence(Unknown, 1_000, 700),
            Unknown
        );
    }

    #[test]
    fn evidence_is_kept_per_upstream_address() {
        let inclusive = route("http://127.0.0.1:9/per-address-a/v1");
        let other = route("http://127.0.0.1:9/per-address-b/v1");
        for _ in 0..ANTHROPIC_INCLUSIVE_USAGE_SAMPLES {
            observe_anthropic_input_tokens(&inclusive, &usage(1_000, 990));
        }
        assert_eq!(
            observe_anthropic_input_tokens(&inclusive, &usage(1_000, 990)),
            AnthropicInputTokens::IncludesCache
        );
        assert_eq!(
            observe_anthropic_input_tokens(&other, &usage(1_000, 990)),
            AnthropicInputTokens::Uncached
        );
    }

    #[test]
    fn official_anthropic_48pct_cache_hit_and_cache_creation_never_flip_to_inclusive() {
        let official = route("https://api.anthropic.com/v1/messages");
        // 官方 Anthropic 即使连续多次出现 85%~95% cache_read / input 比例，也绝不可误判为含缓存口径。
        for _ in 0..5 {
            assert_eq!(
                observe_anthropic_input_tokens(&official, &usage(10_000, 9_000)),
                AnthropicInputTokens::Uncached
            );
        }

        // 第三方中继若 cache_read + cache_creation > input_tokens，立即证明为标准未含缓存口径。
        let relay = route("http://127.0.0.1:9/cache-creation-proof/v1");
        let with_creation = json!({
            "input_tokens": 10_000,
            "cache_read_input_tokens": 8_500,
            "cache_creation_input_tokens": 2_000,
            "output_tokens": 10
        });
        for _ in 0..4 {
            assert_eq!(
                observe_anthropic_input_tokens(&relay, &with_creation),
                AnthropicInputTokens::Uncached
            );
        }
    }
}
