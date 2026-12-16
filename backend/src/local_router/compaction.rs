use base64::Engine as _;

use super::*;

// 压缩请求只在等待响应头时使用固定期限；响应体读取沿用上游响应的总期限
// 与空闲期限，避免把耗时较长的压缩在请求总期限处截断。
pub(crate) const COMPACTION_RESPONSE_HEADER_TIMEOUT: Duration = Duration::from_secs(120);

pub(crate) const CODEY_SUMMARY_PREFIX: &str = "codey-summary-v1:";

pub(crate) async fn write_gateway_compaction_http_error<D: ResponsesDownstream + ?Sized>(
    downstream: &mut D,
    response: UpstreamHttpErrorResponse<'_>,
    resolved: &RouteSelection,
    bridge: ProtocolBridge,
    request_kind: ResponsesRequestKind,
    phase: GatewayCompactionPhase,
) -> Result<()> {
    write_upstream_http_error_with_compaction_phase(
        downstream,
        response,
        resolved,
        bridge,
        request_kind,
        Some(phase),
    )
    .await
}

pub(crate) fn has_valid_codey_summary_marker(item: &Value) -> Result<bool> {
    if item.get("type").and_then(Value::as_str) != Some("compaction") {
        return Ok(false);
    }
    let Some(encoded) = item
        .get("encrypted_content")
        .and_then(Value::as_str)
        .and_then(|text| text.strip_prefix(CODEY_SUMMARY_PREFIX))
    else {
        return Ok(false);
    };
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded)
        .context("Codey 压缩摘要编码无效")?;
    let text = std::str::from_utf8(&bytes).context("Codey 压缩摘要不是有效 UTF-8")?;
    anyhow::ensure!(!text.trim().is_empty(), "Codey 压缩摘要为空");
    Ok(true)
}

pub(crate) fn codey_summary_message(item: &Value) -> Result<Option<Value>> {
    if item.get("type").and_then(Value::as_str) != Some("compaction") {
        return Ok(None);
    }
    let Some(encoded) = item
        .get("encrypted_content")
        .and_then(Value::as_str)
        .and_then(|text| text.strip_prefix(CODEY_SUMMARY_PREFIX))
    else {
        return Ok(None);
    };
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded)
        .context("Codey 压缩摘要编码无效")?;
    let text = String::from_utf8(bytes).context("Codey 压缩摘要不是有效 UTF-8")?;
    anyhow::ensure!(!text.trim().is_empty(), "Codey 压缩摘要为空");
    // 摘要沿用本地压缩的形态，作为普通 user 消息放回历史：developer 会变成
    // system，历史里没有其它消息时 Anthropic 转换会因缺少 messages 失败。
    Ok(Some(
        json!({"type":"message","role":"user","content":[{"type":"input_text","text":text}]}),
    ))
}

pub(crate) fn restore_codey_compaction_summaries(body: &mut Value) -> Result<bool> {
    let mut changed = false;
    if let Some(input) = body.get_mut("input") {
        match input {
            Value::Array(items) => {
                for item in items {
                    if let Some(message) = codey_summary_message(item)? {
                        *item = message;
                        changed = true;
                    }
                }
            }
            item => {
                if let Some(message) = codey_summary_message(item)? {
                    *item = message;
                    changed = true;
                }
            }
        }
    }
    Ok(changed)
}

pub(crate) fn gateway_compaction_model_metadata<'a>(
    metadata: &'a BTreeMap<String, serde_json::Map<String, Value>>,
    provider: &str,
    upstream: &str,
) -> Option<&'a serde_json::Map<String, Value>> {
    // 以实际解析出的线路为准，避免原始模型名命中同名官方模型的预算。
    let canonical = crate::model_id::model_alias(provider, upstream);
    metadata
        .iter()
        .find(|(slug, _)| crate::model_id::equal(slug, &canonical))
        .map(|(_, value)| value)
}

/// 摘要只占后续窗口的一小部分；另一半输出预算留给模型推理。
/// 没有目录声明时使用有限的回退预算，不推测模型的上下文容量。
pub(crate) fn gateway_compaction_output_budget(
    body: &Value,
    metadata: Option<&serde_json::Map<String, Value>>,
) -> Result<u64> {
    let mut budget = 16_384;
    if let Some(metadata) = metadata {
        if let Some(window) = metadata
            .get("context_window")
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
        {
            let percent = metadata
                .get("effective_context_window_percent")
                .and_then(Value::as_u64)
                .unwrap_or(100)
                .min(100);
            budget = budget.min(window.saturating_mul(percent) / 100 / 8);
        }
        if let Some(limit) = metadata
            .get("auto_compact_token_limit")
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
        {
            budget = budget.min(limit / 4);
        }
    }
    for field in ["max_output_tokens", "max_tokens"] {
        if let Some(value) = body.get(field) {
            if value.is_null() {
                continue;
            }
            let limit = value
                .as_u64()
                .filter(|n| *n > 0)
                .with_context(|| format!("{field} 必须为正整数"))?;
            budget = budget.min(limit);
        }
    }
    anyhow::ensure!(budget > 0, "模型上下文预算不足以生成压缩摘要");
    Ok(budget)
}

pub(crate) fn prepare_gateway_compaction(body: &mut Value, output_budget: u64) -> Result<()> {
    let input = body.get_mut("input").context("压缩请求缺少 input")?;
    if let Some(text) = input.as_str() {
        *input = json!({"role":"user","content":[{"type":"input_text","text":text}]});
    }
    if !input.is_array() {
        *input = json!([input.clone()]);
    }
    let items = input.as_array_mut().expect("normalized input");
    if items
        .last()
        .is_some_and(|item| item["type"] == "compaction_trigger")
    {
        items.pop();
    }
    anyhow::ensure!(
        !items
            .iter()
            .any(|item| item["type"] == "compaction_trigger"),
        "压缩触发项必须位于历史末尾"
    );
    // 用 user 角色追加总结指令，三种协议都能转换，也不会被当成助手历史。
    items.push(json!({"role":"user","content":[{"type":"input_text","text":format!("请只输出供下一轮助手继续工作的结构化交接摘要。保留系统指令、用户目标与约束、已完成工作与验证结果、关键事实和文件位置、未完成任务与下一步、需要保留的工具结果。清楚区分已确认事实和假设，不调用工具，不执行新任务。精简重复叙述，摘要目标不超过 {} token，在预算内完整交接，优先保留约束与未完成事项。", (output_budget / 2).max(1))}]}));
    let object = body.as_object_mut().context("压缩请求必须为对象")?;
    for field in ["tools", "tool_choice", "parallel_tool_calls"] {
        object.remove(field);
    }
    object.insert("stream".into(), json!(true));
    object.remove("max_tokens");
    object.insert("max_output_tokens".into(), json!(output_budget));
    Ok(())
}

// Codex 运行时的协作任务载荷使用 Fernet 令牌：版本字节、时间戳、初始向量、
// 按 16 字节分组且至少一组的密文、HMAC。Codey 不持有解密密钥，只能在发送
// 前做结构校验。
const FERNET_PREFIX_BYTES: usize = 1 + 8 + 16;
const FERNET_SUFFIX_BYTES: usize = 32;
const FERNET_BLOCK_BYTES: usize = 16;

enum EncryptedContentRewrite {
    Keep,
    Replace(Value),
    Drop,
}

fn input_items(body: &Value) -> &[Value] {
    match body.get("input") {
        Some(Value::Array(items)) => items,
        Some(item @ Value::Object(_)) => std::slice::from_ref(item),
        _ => &[],
    }
}

pub(crate) fn is_compaction_request(body: &Value, kind: ResponsesRequestKind) -> bool {
    kind == ResponsesRequestKind::Compact
        || input_items(body)
            .iter()
            .any(|item| item["type"] == "compaction_trigger")
}

/// 只转换明确选择兼容端点的压缩请求。调用前须先恢复 WebSocket 增量历史。
pub(crate) fn adapt_compaction_trigger_to_compact(body: &mut Value) -> Result<()> {
    for field in ["conversation", "prompt"] {
        if body.get(field).is_some_and(|value| !value.is_null()) {
            anyhow::bail!("兼容压缩端点无法保留 {field} 引用，请使用原生 Responses 压缩");
        }
    }
    let items = body
        .get("input")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("兼容压缩要求 input 为完整历史数组"))?;
    let trigger = items
        .last()
        .filter(|item| item["type"] == "compaction_trigger")
        .ok_or_else(|| anyhow::anyhow!("兼容压缩要求 compaction_trigger 位于历史末尾"))?;
    if trigger.as_object().is_none_or(|object| object.len() != 1)
        || items[..items.len() - 1]
            .iter()
            .any(|item| item["type"] == "compaction_trigger")
    {
        anyhow::bail!("兼容压缩只支持单个不带额外参数的 compaction_trigger");
    }
    // compact 接口接收整个历史窗口，保留其中所有消息、工具结果和加密项。
    body["input"].as_array_mut().expect("validated input").pop();
    body.as_object_mut()
        .expect("validated compaction request")
        .retain(|key, _| {
            matches!(
                key.as_str(),
                "model"
                    | "input"
                    | "instructions"
                    | "previous_response_id"
                    | "prompt_cache_key"
                    | "prompt_cache_options"
                    | "prompt_cache_retention"
                    | "service_tier"
            )
        });
    Ok(())
}

pub(crate) enum CompactionResponseFormat {
    Responses,
    Compact,
    CompactToResponses,
}

pub(crate) fn validate_portable_context(body: &Value) -> Result<()> {
    validate_portable_context_items(input_items(body), false)
}

fn validate_portable_context_items(items: &[Value], allow_trigger: bool) -> Result<()> {
    let is_compaction = |item: &Value| {
        matches!(
            item.get("type").and_then(Value::as_str),
            Some("compaction" | "compaction_trigger")
        )
    };
    for (index, item) in items.iter().enumerate() {
        // 末尾的无参数触发项是当前压缩操作，不携带旧线路的加密历史。
        if allow_trigger
            && index + 1 == items.len()
            && item["type"] == "compaction_trigger"
            && item.as_object().is_some_and(|object| object.len() == 1)
        {
            continue;
        }
        if has_valid_codey_summary_marker(item)? {
            continue;
        }
        let content = item.get("content");
        if is_compaction(item)
            || content.is_some_and(|content| {
                is_compaction(content)
                    || content
                        .as_array()
                        .is_some_and(|parts| parts.iter().any(is_compaction))
            })
        {
            anyhow::bail!(
                "context_not_portable: compaction 历史不能转换到当前线路；请回到原线路完成本地摘要后再切换"
            );
        }
    }
    Ok(())
}

pub(crate) fn validate_cross_route_context(body: &Value) -> Result<()> {
    validate_cross_route_history_items(body)?;
    if responses_previous_response_id(body).is_some() {
        anyhow::bail!(
            "context_not_portable: previous_response_id 属于上一条线路，无法完整恢复续接历史；请重新发送完整上下文"
        );
    }
    Ok(())
}

pub(crate) fn validate_cross_route_history_items(body: &Value) -> Result<()> {
    validate_portable_context_items(input_items(body), true)?;
    fn contains_item_reference(value: &Value) -> bool {
        if value.get("type").and_then(Value::as_str) == Some("item_reference") {
            return true;
        }
        match value {
            Value::Array(items) => items.iter().any(contains_item_reference),
            Value::Object(object) => object.values().any(contains_item_reference),
            _ => false,
        }
    }
    if input_items(body).iter().any(contains_item_reference) {
        anyhow::bail!("context_not_portable: item_reference 属于上一条线路，不能发送到新的供应商");
    }
    Ok(())
}

/// 原生 Responses 线路在发送前统一处理协作任务载荷、跨线路及已被上游拒绝的 reasoning 状态。
pub(crate) fn normalize_native_responses_context(
    body: &mut Value,
    discard_opaque_reasoning: bool,
) -> bool {
    let mut changed = restore_codey_compaction_summaries(body).unwrap_or(false);
    changed |= normalize_native_responses_context_without_summaries(body, discard_opaque_reasoning);
    changed
}

pub(crate) fn normalize_native_responses_context_without_summaries(
    body: &mut Value,
    discard_opaque_reasoning: bool,
) -> bool {
    let mut changed = normalize_encrypted_agent_payloads(body);
    changed |= strip_rejected_reasoning_items(body);
    changed |= deduplicate_native_function_call_arguments(body);
    // 同一线路必须原样回传 reasoning，包括第三方 thinking 模式需要的明文内容。
    // 换线路时只去掉上一供应商的密文，可见摘要改成官方可接受的 summary。
    if discard_opaque_reasoning {
        changed |= port_reasoning_history(body);
    }
    changed
}

/// 幂等的原生 Responses 请求体整理：统一执行密文载荷、已拒推理剥离、工具清单还原、
/// 第三方/官方历史整理与可选协作命名空间改名。调用方在摘要已还原后只需执行一次，
/// 仅在实际展开了新历史后才再次调用。
pub(crate) fn prepare_native_responses_body(
    body: &mut Value,
    official_account: bool,
    compacting: bool,
    discard_opaque_reasoning: bool,
    collaboration_alias: Option<&CollaborationAlias>,
) -> bool {
    let mut changed =
        normalize_native_responses_context_without_summaries(body, discard_opaque_reasoning);
    if !compacting && !official_account {
        changed |= rehydrate_native_tool_manifest(body);
    }
    if !official_account {
        changed |= replay_third_party_agent_messages(body);
        changed |= defer_interleaved_tool_output_prompts(body);
    }
    if official_account {
        changed |= sanitize_official_upstream_history(body);
    }
    if let Some(alias) = collaboration_alias {
        changed |= alias.alias_history(body);
    }
    changed
}

/// DeepSeek 官方 Responses 要求回放 `reasoning_text`。其它地址保持原请求，
/// 等上游明确拒绝后再走同线路补明文。
pub(crate) fn upstream_replays_reasoning_text(upstream_url: &str) -> bool {
    let host = reqwest::Url::parse(upstream_url.trim())
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_else(|| {
            upstream_url
                .trim()
                .trim_start_matches("https://")
                .trim_start_matches("http://")
                .trim_start_matches("wss://")
                .trim_start_matches("ws://")
                .split(['/', '?', '#'])
                .next()
                .unwrap_or_default()
                .split('@')
                .next_back()
                .unwrap_or_default()
                .to_string()
        });
    let host = host.trim().trim_matches(['[', ']']).to_ascii_lowercase();
    let host = host.split(':').next().unwrap_or(host.as_str());
    host == "deepseek.com" || host.ends_with(".deepseek.com")
}

#[cfg(test)]
pub(crate) fn should_replay_reasoning_text(
    official_account: bool,
    bridge: ProtocolBridge,
    request_kind: ResponsesRequestKind,
    compacting: bool,
    upstream_url: &str,
) -> bool {
    !official_account
        && !compacting
        && request_kind == ResponsesRequestKind::Create
        && matches!(
            bridge,
            ProtocolBridge::NativeResponses | ProtocolBridge::ResponsesToChatCompletions
        )
        && upstream_replays_reasoning_text(upstream_url)
}

// 第三方 thinking 模式只校验 reasoning 明文是否存在，占位文本不影响后续回答。
pub(crate) const MISSING_REASONING_TEXT_PLACEHOLDER: &str = "(thinking unavailable)";

/// 部分第三方 thinking 模式（DeepSeek 等）要求把上一轮的 reasoning 明文原样
/// 回传，而 Codex 回放历史时会省略 reasoning 项的明文 content，只保留
/// encrypted_content。已有 `summary` 时用摘要原文回填，没有摘要才补占位文本。
/// 已经没有 reasoning 项的助手回合补回一项占位。Chat Completions 则给缺少
/// `reasoning_content` 的助手消息补上转换时留下的摘要，没有摘要才用占位。
/// 已有明文的项保持不变。
/// 首次发往需要回放明文的上游时，只把已有摘要还原进 reasoning 项。
/// 没有摘要的回合仍留给失败后的占位重试，避免给普通请求补造推理项。
/// Chat Completions 转换会丢掉 `summary`，因此 DeepSeek 必须在转换前调用。
pub(crate) fn restore_reasoning_text_from_summary(body: &mut Value) -> bool {
    let Some(input) = body.get_mut("input") else {
        return false;
    };
    match input {
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                changed |= restore_reasoning_item_from_summary(item);
            }
            changed
        }
        item @ Value::Object(_) => restore_reasoning_item_from_summary(item),
        _ => false,
    }
}

fn restore_reasoning_item_from_summary(item: &mut Value) -> bool {
    // 已有明文时摘要不必再拼一遍；没有摘要的项留给失败后的占位重试。
    item.get("type").and_then(Value::as_str) == Some("reasoning")
        && !reasoning_item_has_text(item)
        && summary_replay_text(item).is_some()
        && fill_reasoning_item_text(item)
}

#[cfg(test)]
pub(crate) fn fill_missing_reasoning_text(body: &mut Value) -> bool {
    fill_missing_reasoning_text_with_chat_summaries(body, &[])
}

/// `chat_summaries` 与转换后仍缺少明文的 assistant 消息对齐。
/// 空切片表示这些消息都补占位。原生 `input` 仍从各自的 summary 回填，忽略该参数。
pub(crate) fn fill_missing_reasoning_text_with_chat_summaries(
    body: &mut Value,
    chat_summaries: &[Option<String>],
) -> bool {
    if let Some(input) = body.get_mut("input") {
        return match input {
            Value::Array(items) => {
                let mut changed = false;
                for item in items.iter_mut() {
                    changed |= fill_reasoning_item_text(item);
                }
                changed |= insert_missing_reasoning_items(items);
                changed
            }
            item @ Value::Object(_) => fill_reasoning_item_text(item),
            _ => false,
        };
    }
    fill_missing_chat_reasoning_content(body, chat_summaries)
}

fn fill_reasoning_item_text(item: &mut Value) -> bool {
    if item.get("type").and_then(Value::as_str) != Some("reasoning")
        || reasoning_item_has_text(item)
    {
        return false;
    }
    let replay = reasoning_replay_part(item);
    let Some(object) = item.as_object_mut() else {
        return false;
    };
    if object.get("content").is_none() {
        object.insert("content".to_string(), Value::Array(vec![replay]));
        return true;
    }
    let Some(content) = object.get_mut("content") else {
        return false;
    };
    match content {
        Value::Array(parts) => {
            // 空白片段一并清理，只留下可回放的明文。
            parts.retain(|part| !is_reasoning_text_part(part));
            parts.push(replay);
            true
        }
        Value::Object(_) => {
            *content = replay;
            true
        }
        _ => {
            *content = Value::Array(vec![replay]);
            true
        }
    }
}

fn reasoning_replay_part(item: &Value) -> Value {
    json!({
        "type": "reasoning_text",
        "text": summary_replay_text(item)
            .unwrap_or_else(|| MISSING_REASONING_TEXT_PLACEHOLDER.to_string()),
    })
}

fn reasoning_text_placeholder() -> Value {
    json!({"type":"reasoning_text","text":MISSING_REASONING_TEXT_PLACEHOLDER})
}

fn placeholder_reasoning_item() -> Value {
    json!({
        "type": "reasoning",
        "summary": [],
        "content": [reasoning_text_placeholder()],
    })
}

/// 切模型后 reasoning 项已被删除。每个助手回合开头补一项占位，供思考模式回传。
/// 同一回合里的工具调用和工具结果保持在一起，不在结果后面再插一条推理。
fn insert_missing_reasoning_items(items: &mut Vec<Value>) -> bool {
    let mut changed = false;
    let mut index = 0;
    while index < items.len() {
        if !is_assistant_side_item(&items[index]) {
            index += 1;
            continue;
        }
        let mut end = index;
        while end < items.len() && !is_user_turn_boundary(&items[end]) {
            end += 1;
        }
        if items[index..end].iter().any(reasoning_item_has_text) {
            index = end;
            continue;
        }
        items.insert(index, placeholder_reasoning_item());
        changed = true;
        index = end + 1;
    }
    changed
}

fn is_user_turn_boundary(item: &Value) -> bool {
    matches!(
        item.get("role").and_then(Value::as_str),
        Some("user" | "system" | "developer")
    )
}

fn is_assistant_side_item(item: &Value) -> bool {
    let item_type = item.get("type").and_then(Value::as_str);
    let role = item.get("role").and_then(Value::as_str);
    match item_type {
        Some(
            "reasoning" | "function_call" | "custom_tool_call" | "tool_search_call"
            | "web_search_call",
        ) => true,
        Some("message") => role == Some("assistant"),
        Some(
            "function_call_output"
            | "custom_tool_call_output"
            | "tool_search_output"
            | "compaction",
        ) => false,
        _ => role == Some("assistant"),
    }
}

pub(crate) fn reasoning_item_has_text(item: &Value) -> bool {
    if item.get("type").and_then(Value::as_str) != Some("reasoning") {
        return false;
    }
    match item.get("content") {
        Some(Value::Array(parts)) => parts.iter().any(reasoning_part_has_text),
        Some(part @ Value::Object(_)) => reasoning_part_has_text(part),
        _ => false,
    }
}

fn fill_missing_chat_reasoning_content(body: &mut Value, summaries: &[Option<String>]) -> bool {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return false;
    };
    let mut changed = false;
    let mut summary_index = 0;
    for message in messages {
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        if message
            .get("reasoning_content")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty())
        {
            continue;
        }
        let text = if summaries.is_empty() {
            MISSING_REASONING_TEXT_PLACEHOLDER.to_string()
        } else {
            let text = summaries
                .get(summary_index)
                .and_then(|summary| summary.clone())
                .filter(|summary| !summary.trim().is_empty())
                .unwrap_or_else(|| MISSING_REASONING_TEXT_PLACEHOLDER.to_string());
            summary_index += 1;
            text
        };
        let Some(object) = message.as_object_mut() else {
            continue;
        };
        object.insert("reasoning_content".to_string(), Value::String(text));
        changed = true;
    }
    changed
}

fn reasoning_part_has_text(part: &Value) -> bool {
    is_reasoning_text_part(part)
        && part
            .get("text")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty())
}

fn is_reasoning_text_part(part: &Value) -> bool {
    matches!(
        part.get("type").and_then(Value::as_str),
        Some("reasoning_text" | "text")
    )
}

/// 协作任务正文由 Codex 运行时刻写入 `agent_message` 的 `encrypted_content`
/// 字段，交给持有密钥的上游解密；线路本身不判断内容。第三方线路经常把该
/// 字段直接写成明文，接收方解密失败会拒绝整条请求。Chat Completions 和
/// Anthropic Messages 都表达不了这个字段，转换时只能丢弃，任务正文会随之
/// 消失，因此先按结构识别：令牌形态留给原生 Responses，适配线路显式拒绝；
/// 其余形态改写为可见文本。
pub(crate) fn normalize_encrypted_agent_payloads(body: &mut Value) -> bool {
    match body.get_mut("input") {
        Some(Value::Array(items)) => {
            let mut changed = false;
            for item in items {
                changed |= normalize_agent_message_item(item);
            }
            changed
        }
        Some(item @ Value::Object(_)) => normalize_agent_message_item(item),
        _ => false,
    }
}

/// Chat 和 Anthropic 无法解密协作任务，必须在转换丢弃不透明内容前拒绝。
/// 只检查 agent_message，其他消息的推理状态仍按原有规则处理。
pub(crate) fn validate_adapted_agent_payloads(body: &Value) -> Result<()> {
    let is_encrypted_payload = |part: &Value| {
        part.get("type").and_then(Value::as_str) == Some("encrypted_content")
            && part
                .get("encrypted_content")
                .and_then(Value::as_str)
                .is_some_and(is_codex_encrypted_payload)
    };
    for item in input_items(body) {
        if item.get("type").and_then(Value::as_str) != Some("agent_message") {
            continue;
        }
        if item.get("content").is_some_and(|content| {
            is_encrypted_payload(content)
                || content
                    .as_array()
                    .is_some_and(|parts| parts.iter().any(is_encrypted_payload))
        }) {
            anyhow::bail!(
                "context_not_portable: 当前线路无法解密子代理任务正文，请使用原生 Responses 线路或重新提供明文任务"
            );
        }
    }
    Ok(())
}

fn normalize_agent_message_item(item: &mut Value) -> bool {
    if item.get("type").and_then(Value::as_str) != Some("agent_message") {
        return false;
    }
    let Some(object) = item.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    let mut drop_content = false;
    match object.get_mut("content") {
        Some(Value::Array(parts)) => {
            parts.retain_mut(|part| match encrypted_content_rewrite(part) {
                EncryptedContentRewrite::Keep => true,
                EncryptedContentRewrite::Replace(replacement) => {
                    *part = replacement;
                    changed = true;
                    true
                }
                EncryptedContentRewrite::Drop => {
                    changed = true;
                    false
                }
            })
        }
        Some(part @ Value::Object(_)) => match encrypted_content_rewrite(part) {
            EncryptedContentRewrite::Keep => {}
            EncryptedContentRewrite::Replace(replacement) => {
                *part = replacement;
                changed = true;
            }
            EncryptedContentRewrite::Drop => {
                changed = true;
                drop_content = true;
            }
        },
        _ => {}
    }
    if drop_content {
        object.remove("content");
    }
    changed
}

fn encrypted_content_rewrite(part: &Value) -> EncryptedContentRewrite {
    if part.get("type").and_then(Value::as_str) != Some("encrypted_content") {
        return EncryptedContentRewrite::Keep;
    }
    let Some(payload) = part.get("encrypted_content").and_then(Value::as_str) else {
        return EncryptedContentRewrite::Drop;
    };
    if is_codex_encrypted_payload(payload) {
        return EncryptedContentRewrite::Keep;
    }
    if payload.trim().is_empty() {
        return EncryptedContentRewrite::Drop;
    }
    EncryptedContentRewrite::Replace(json!({"type":"input_text","text":payload}))
}

fn is_codex_encrypted_payload(value: &str) -> bool {
    const MIN_FERNET_BYTES: usize = FERNET_PREFIX_BYTES + FERNET_SUFFIX_BYTES + FERNET_BLOCK_BYTES;
    const MIN_FERNET_BASE64_LEN: usize = (MIN_FERNET_BYTES * 4).div_ceil(3);
    let encoded = value.trim().trim_end_matches('=');
    let bytes = encoded.as_bytes();
    // O(1) 前缀与长度过滤：Fernet 版本字节 0x80 的 base64url 首字符必为 'g'，
    // 次字符高两位必为 00（即 'A'..='P'）。先拦截绝大多数普通明文，避免无谓解码分配。
    if bytes.len() < MIN_FERNET_BASE64_LEN || bytes[0] != b'g' || !matches!(bytes[1], b'A'..=b'P') {
        return false;
    }
    let remainder = match bytes.len() % 4 {
        0 => 0,
        2 => 1,
        3 => 2,
        _ => return false,
    };
    let decoded_len = (bytes.len() / 4) * 3 + remainder;
    if decoded_len < MIN_FERNET_BYTES
        || !(decoded_len - FERNET_PREFIX_BYTES - FERNET_SUFFIX_BYTES)
            .is_multiple_of(FERNET_BLOCK_BYTES)
    {
        return false;
    }
    let Ok(decoded) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded) else {
        return false;
    };
    decoded.first() == Some(&0x80)
        && decoded.len() >= MIN_FERNET_BYTES
        && (decoded.len() - FERNET_PREFIX_BYTES - FERNET_SUFFIX_BYTES)
            .is_multiple_of(FERNET_BLOCK_BYTES)
}

/// 换线路时保留可见推理摘要，去掉上一供应商才能校验的密文和 `reasoning_text`。
/// 没有任何可见文本的推理项仍然删除。
fn port_reasoning_history(body: &mut Value) -> bool {
    rewrite_history_items(body, port_reasoning_item)
}

fn rewrite_history_items(body: &mut Value, rewrite: fn(&mut Value) -> HistoryItemRewrite) -> bool {
    let Some(input) = body.get_mut("input") else {
        return false;
    };
    match input {
        Value::Array(items) => {
            let mut changed = false;
            items.retain_mut(|item| match rewrite(item) {
                HistoryItemRewrite::Keep => true,
                HistoryItemRewrite::Changed => {
                    changed = true;
                    true
                }
                HistoryItemRewrite::Drop => {
                    changed = true;
                    false
                }
            });
            changed
        }
        Value::Object(_) => match rewrite(input) {
            HistoryItemRewrite::Drop => {
                *input = Value::Array(Vec::new());
                true
            }
            HistoryItemRewrite::Changed => true,
            HistoryItemRewrite::Keep => false,
        },
        _ => false,
    }
}

pub(crate) enum HistoryItemRewrite {
    Keep,
    Changed,
    Drop,
}

pub(crate) fn port_reasoning_item(item: &mut Value) -> HistoryItemRewrite {
    if item.get("type").and_then(Value::as_str) != Some("reasoning") {
        return HistoryItemRewrite::Keep;
    }
    let content_texts = reasoning_content_texts(item.get("content"));
    let summary_text = summary_replay_text(item);
    if summary_text.is_none() && content_texts.is_empty() {
        return HistoryItemRewrite::Drop;
    }
    let had_encrypted = item.get("encrypted_content").is_some();
    let content_nonempty = item
        .get("content")
        .is_some_and(|content| !reasoning_content_is_empty(content));
    let Some(object) = item.as_object_mut() else {
        return HistoryItemRewrite::Drop;
    };
    let mut changed = false;
    if had_encrypted {
        object.remove("encrypted_content");
        changed = true;
    }
    if summary_text.is_none() {
        object.insert(
            "summary".to_string(),
            Value::Array(
                content_texts
                    .into_iter()
                    .map(|text| json!({"type":"summary_text","text":text}))
                    .collect(),
            ),
        );
        changed = true;
    }
    if content_nonempty {
        object.insert("content".to_string(), Value::Array(Vec::new()));
        changed = true;
    }
    if changed {
        HistoryItemRewrite::Changed
    } else {
        HistoryItemRewrite::Keep
    }
}

/// 官方请求始终检查外来条目，不依赖重启后可能丢失的线路绑定。
/// Codex 允许缺省 id，不能据此判断来源；只有前缀不符的 reasoning
/// 才移植可见摘要并去掉旧密文，消息和工具调用只去掉外来 id。
pub(crate) fn sanitize_official_upstream_history(body: &mut Value) -> bool {
    rewrite_history_items(body, sanitize_official_history_item)
}

fn sanitize_official_history_item(item: &mut Value) -> HistoryItemRewrite {
    let prefix = match item.get("type").and_then(Value::as_str) {
        Some("reasoning") => "rs",
        Some("message") => "msg",
        Some("function_call") => "fc",
        _ => return HistoryItemRewrite::Keep,
    };
    let Some(id) = item.get("id").and_then(Value::as_str) else {
        return HistoryItemRewrite::Keep;
    };
    if id.starts_with(prefix) {
        return HistoryItemRewrite::Keep;
    }
    if prefix == "rs" && matches!(port_reasoning_item(item), HistoryItemRewrite::Drop) {
        return HistoryItemRewrite::Drop;
    }
    item.as_object_mut()
        .expect("typed history item is an object")
        .remove("id");
    HistoryItemRewrite::Changed
}

fn reasoning_content_texts(content: Option<&Value>) -> Vec<String> {
    match content {
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| {
                if !is_reasoning_text_part(part) {
                    return None;
                }
                part.get("text")
                    .and_then(Value::as_str)
                    .filter(|text| !text.trim().is_empty())
                    .map(str::to_string)
            })
            .collect(),
        Some(part @ Value::Object(_)) if is_reasoning_text_part(part) => part
            .get("text")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .map(str::to_string)
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

fn reasoning_content_is_empty(content: &Value) -> bool {
    match content {
        Value::Array(parts) => parts.is_empty(),
        Value::Null => true,
        _ => false,
    }
}

pub(crate) fn summary_replay_text(item: &Value) -> Option<String> {
    let Value::Array(parts) = item.get("summary")? else {
        return None;
    };
    let texts = parts
        .iter()
        .filter_map(|part| {
            let kind = part.get("type").and_then(Value::as_str);
            if !matches!(kind, Some("summary_text" | "text") | None) {
                return None;
            }
            part.get("text")
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
        })
        .collect::<Vec<_>>();
    if texts.is_empty() {
        None
    } else {
        Some(texts.join("\n"))
    }
}

// Only in-flight work is owned here. Codex remains responsible for history
// versions, retries and installing a successful compaction result.
#[derive(Debug)]
pub(crate) struct CompactionOperation {
    pub(crate) thread_key: Option<String>,
    pub(crate) cancel: tokio::sync::watch::Sender<bool>,
    pub(crate) finished: tokio::sync::watch::Sender<bool>,
}

pub(crate) struct CompactionGuard {
    bindings: Arc<Mutex<RouteBindings>>,
    keys: Vec<String>,
    id: Uuid,
    operation: Arc<CompactionOperation>,
}

impl CompactionGuard {
    pub(crate) fn acquire(bindings: &Arc<Mutex<RouteBindings>>, keys: Vec<String>) -> Result<Self> {
        let mut state = bindings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if keys.iter().any(|key| state.compacting.contains(key)) {
            anyhow::bail!("同一会话已有压缩请求正在执行，请等待完成后重试");
        }
        state.compacting.extend(keys.iter().cloned());
        let id = Uuid::new_v4();
        let operation = Arc::new(CompactionOperation {
            // session-only 主会话已由 request_binding_keys 建立 thread-id 别名。
            // 子任务共用的 session-id 不能用来取消父任务或其它线程。
            thread_key: keys
                .iter()
                .find(|key| key.starts_with("thread-id:"))
                .cloned(),
            cancel: tokio::sync::watch::channel(false).0,
            finished: tokio::sync::watch::channel(false).0,
        });
        state
            .compaction_operations
            .insert(id, Arc::clone(&operation));
        Ok(Self {
            bindings: Arc::clone(bindings),
            keys,
            id,
            operation,
        })
    }
}

impl Drop for CompactionGuard {
    fn drop(&mut self) {
        let mut state = self
            .bindings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for key in &self.keys {
            state.compacting.remove(key);
        }
        state.compaction_operations.remove(&self.id);
        // 内层请求 future 和 PortableAttempt 先退出，再释放互斥并通知停止接口。
        self.operation.finished.send_replace(true);
    }
}

#[derive(Debug)]
pub(crate) struct CompactionInterrupted;

impl std::fmt::Display for CompactionInterrupted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("压缩请求已停止")
    }
}

impl std::error::Error for CompactionInterrupted {}

// 收到停止后，剩余交付、状态提交与传输收尾共用期限，给停止接口留出余量。
pub(crate) const COMPACTION_DELIVERY_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CompactionDelivery {
    started: bool,
    finish_event_stream: bool,
    deadline: Option<tokio::time::Instant>,
}

tokio::task_local! {
    static COMPACTION_DELIVERY: tokio::sync::watch::Sender<CompactionDelivery>;
}

/// 只在开始写当前请求的响应时调用；等待上游、Pong 和排队请求不进入提交阶段。
pub(crate) fn begin_compaction_delivery() {
    let _ = COMPACTION_DELIVERY.try_with(|delivery| {
        delivery.send_modify(|state| state.started = true);
    });
}

async fn compaction_cancelled(cancelled: &mut tokio::sync::watch::Receiver<bool>) {
    while !*cancelled.borrow_and_update() {
        if cancelled.changed().await.is_err() {
            break;
        }
    }
}

pub(crate) async fn await_compaction_operation<F>(
    mut cancelled: tokio::sync::watch::Receiver<bool>,
    future: F,
) -> Result<CompactionDelivery>
where
    F: std::future::Future<Output = Result<()>>,
{
    let (delivery, state) = tokio::sync::watch::channel(CompactionDelivery::default());
    let work = COMPACTION_DELIVERY.scope(delivery, future);
    tokio::pin!(work);
    let deadline = tokio::select! {
        biased;
        _ = compaction_cancelled(&mut cancelled) => {
            // 一旦开始写回，继续驱动同一个 future，连同 PortableAttempt 和原生
            // 绑定的提交一起结束；不能丢掉已进入 socket 缓冲区的成功终态。
            if !state.borrow().started {
                return Err(CompactionInterrupted.into());
            }
            tokio::time::Instant::now() + COMPACTION_DELIVERY_TIMEOUT
        },
        result = &mut work => {
            result?;
            return Ok(*state.borrow());
        },
    };
    // 超时会先销毁工作 future 和正在写入的 WebSocket，再释放操作锁。
    // HTTP 使用 Connection: close，调用方退出后直接丢弃未写完的连接。
    tokio::time::timeout_at(deadline, &mut work)
        .await
        .context("压缩结果交付超时")
        .context(DownstreamClosed)??;
    Ok(CompactionDelivery {
        deadline: Some(deadline),
        ..*state.borrow()
    })
}

async fn write_compaction_response_as_events<D: ResponsesDownstream + ?Sized>(
    downstream: &mut D,
    response: &Value,
) -> Result<()> {
    write_responses_response_events(downstream, response).await?;
    // HTTP 成功终态完整写出后，先提交票据、检查点和原生绑定，再单独结束分块传输。
    // 直接调用转换器的场景仍使用原有收尾流程。
    if !downstream.is_websocket()
        && COMPACTION_DELIVERY
            .try_with(|delivery| delivery.send_modify(|state| state.finish_event_stream = true))
            .is_ok()
    {
        return Ok(());
    }
    downstream.finish_event_stream().await
}

async fn finish_compaction_event_stream<D: ResponsesDownstream + ?Sized>(
    downstream: &mut D,
    mut cancelled: tokio::sync::watch::Receiver<bool>,
    deadline: Option<tokio::time::Instant>,
) {
    let finish = downstream.finish_delivered_compaction_stream();
    tokio::pin!(finish);
    let deadline = if let Some(deadline) = deadline {
        deadline
    } else {
        tokio::select! {
            biased;
            _ = compaction_cancelled(&mut cancelled) => {
                tokio::time::Instant::now() + COMPACTION_DELIVERY_TIMEOUT
            },
            () = &mut finish => return,
        }
    };
    // 逻辑结果已提交；结束 chunk 的失败或超时只结束连接，不再改变交付结果。
    let _ = tokio::time::timeout_at(deadline, finish).await;
}

pub(crate) fn compaction_exclusion_keys(
    request: &HttpRequest,
    body: &Value,
) -> Result<Vec<String>> {
    // 压缩互斥只锁定当前线程（含 session-only 主会话的 thread-id 别名），
    // 不占用整棵会话树共享的 session-id，避免主子代理或并行子代理同时压缩时互相 409。
    // 缺少自身 thread-id 的子代理或匿名请求退回按请求正文去重。
    if let Some(key) = portable_request_key(request) {
        return Ok(vec![key]);
    }
    let mut hasher = Sha256::new();
    serde_json::to_writer(&mut hasher, body)?;
    Ok(vec![format!("compact-input:{:x}", hasher.finalize())])
}

impl RouterServer {
    pub(crate) async fn proxy_with_compaction_budget<D: ResponsesDownstream + ?Sized>(
        &self,
        request: HttpRequest,
        body: Value,
        encoded_body: Option<Vec<u8>>,
        kind: ResponsesRequestKind,
        downstream: &mut D,
    ) -> Result<()> {
        if !is_compaction_request(&body, kind) {
            return Box::pin(self.proxy_parsed_responses_inner(
                request,
                body,
                encoded_body,
                kind,
                downstream,
            ))
            .await;
        }
        // ponytail: without a concrete thread identifier only identical requests
        // can be deduplicated; a host revision is required for stronger idempotency.
        let keys = compaction_exclusion_keys(&request, &body)?;
        let guard = match CompactionGuard::acquire(&self.bindings, keys) {
            Ok(guard) => guard,
            Err(error) => {
                return downstream
                    .write_error(409, "compaction_in_progress", error.to_string(), None)
                    .await;
            }
        };
        // 压缩结果必须完整校验后才能写回下游：等待上游期间不能先开始 SSE 或
        // HTTP 响应，否则失败时只能在已经开始的响应里追加 JSON 错误。
        downstream.set_compaction_disconnect_monitor(true);
        let cancelled = guard.operation.cancel.subscribe();
        let result = await_compaction_operation(
            cancelled.clone(),
            Box::pin(self.proxy_parsed_responses_inner(
                request,
                body,
                encoded_body,
                kind,
                downstream,
            )),
        )
        .await;
        downstream.set_compaction_disconnect_monitor(false);
        let result = match result {
            Ok(delivery) => {
                if delivery.finish_event_stream {
                    finish_compaction_event_stream(downstream, cancelled, delivery.deadline).await;
                }
                Ok(())
            }
            Err(error) => Err(error),
        };
        if result
            .as_ref()
            .is_err_and(|error| error.is::<CompactionInterrupted>())
            && let Some(probe) = downstream.request_log_probe()
        {
            probe.mark_cancelled("compaction_interrupted");
            probe.finish_cancelled();
        }
        drop(guard);
        result
    }
}

pub(crate) fn validate_compaction_result(value: &Value, v2: bool) -> Result<()> {
    check_context_length_error(value)?;
    // A valid candidate must also fit in the next request. Ciphertext byte
    // length cannot establish token count or semantic quality; Codex rechecks
    // the target model budget before installing/sending its history.
    bounded_json_bytes(value, MAX_REQUEST_BYTES)?;
    let status = value.get("status");
    if (v2 || status.is_some()) && status.and_then(Value::as_str) != Some("completed") {
        anyhow::bail!("远程压缩未成功完成");
    }
    if value.get("error").is_some_and(|error| !error.is_null()) {
        anyhow::bail!("远程压缩返回错误");
    }
    let output = value
        .get("output")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("远程压缩缺少 output 数组"))?;
    let mut count = 0;
    for item in output {
        if item.get("type").and_then(Value::as_str).is_none() {
            anyhow::bail!("远程压缩包含无效的输出项");
        }
        if item["type"] == "compaction" {
            count += 1;
            if item
                .get("encrypted_content")
                .and_then(Value::as_str)
                .is_none_or(|s| s.trim().is_empty())
            {
                anyhow::bail!("远程压缩缺少有效的 encrypted_content");
            }
        }
    }
    if count != 1 {
        anyhow::bail!("远程压缩必须返回且仅返回一个 compaction 项，实际收到 {count} 个");
    }
    Ok(())
}

#[derive(Default)]
struct CompactionAccumulator {
    response: Option<Value>,
    output: BTreeMap<u64, Value>,
    output_count: u64,
    ordinary_response: bool,
}
impl SseFrameAccumulator for CompactionAccumulator {
    const PROTOCOL_LABEL: &'static str = "Responses compaction";
    const READ_OPERATION: &'static str = "读取远程压缩响应失败";
    // A compaction item carries the complete encrypted snapshot in one frame.
    // collect_sse_frames still enforces the cumulative response/memory budgets.
    const MAX_BUFFER_BYTES: usize = MAX_UPSTREAM_RESPONSE_BYTES;
    fn ingest_frame(&mut self, data: &str, trailing: bool) -> Result<()> {
        let event = sse_json_frame(data, Self::PROTOCOL_LABEL, trailing)?;
        check_context_length_error(&event)?;
        if self.ordinary_response {
            check_gateway_summary_failure(&event)?;
        }
        match event.get("type").and_then(Value::as_str) {
            Some("response.output_item.added" | "response.output_item.done") => {
                let index = event["output_index"]
                    .as_u64()
                    .ok_or_else(|| anyhow::anyhow!("远程压缩输出项缺少有效的 output_index"))?;
                self.output_count = self.output_count.max(
                    index
                        .checked_add(1)
                        .ok_or_else(|| anyhow::anyhow!("远程压缩 output_index 超过上限"))?,
                );
                if event["type"] == "response.output_item.added" {
                    return Ok(());
                }
                if let Some(previous) = self.output.get(&index)
                    && previous != &event["item"]
                {
                    anyhow::bail!("远程压缩包含冲突的 output_index");
                }
                self.output.insert(index, event["item"].clone());
            }
            Some("response.completed") => {
                let mut response = event["response"].clone();
                if !response.is_object() {
                    anyhow::bail!("远程压缩完成事件缺少有效的 response");
                }
                // Completed events may omit the output already sent in item.done.
                // Never restore item.added: its encrypted content may be incomplete.
                if response.get("output").is_none()
                    || response["output"].as_array().is_some_and(Vec::is_empty)
                {
                    if self.output.keys().copied().ne(0..self.output_count) {
                        anyhow::bail!("远程压缩输出项不连续，无法恢复完整结果");
                    }
                    response["output"] =
                        Value::Array(std::mem::take(&mut self.output).into_values().collect());
                }
                // The event itself establishes completion, even if a provider
                // omits the redundant response.status field.
                if response.get("status").is_none() {
                    response["status"] = json!("completed");
                }
                if self.ordinary_response {
                    check_gateway_summary_failure(&response)?;
                } else {
                    validate_compaction_result(&response, true)?;
                }
                self.response = Some(response);
            }
            Some("response.failed" | "response.incomplete" | "error") => {
                anyhow::bail!("远程压缩返回失败或未完成终态")
            }
            _ => {}
        }
        Ok(())
    }
    fn finished(&self) -> bool {
        self.response.is_some()
    }
}

fn check_gateway_summary_failure(value: &Value) -> Result<()> {
    check_context_length_error(value)?;
    if value.get("error").is_some_and(|error| !error.is_null())
        || value
            .pointer("/response/error")
            .is_some_and(|error| !error.is_null())
        || matches!(
            value["type"].as_str(),
            Some("response.failed" | "response.incomplete" | "error")
        )
        || matches!(
            value["status"].as_str(),
            Some("failed" | "incomplete" | "in_progress" | "cancelled")
        )
    {
        return Err(UpstreamStreamFailure(value.clone()).into());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn write_gateway_compaction<D: ResponsesDownstream + ?Sized>(
    downstream: &mut D,
    response: reqwest::Response,
    bridge: ProtocolBridge,
    model: &str,
    stream: bool,
    route: &RouteTarget,
    tool_bridge: &ResponsesToolBridge,
    mut portable_attempt: Option<&mut PortableAttempt>,
    phase: GatewayCompactionPhase,
) -> Result<()> {
    let probe = downstream.request_log_probe().cloned();
    let upstream_request_id = upstream_request_id_from_headers(response.headers());
    let mut retry_advice = None;
    let result = await_upstream(downstream, async {
        let mut prepared =
            prepare_upstream_response(response, "读取压缩摘要响应失败", probe.as_ref()).await?;
        retry_advice = prepared.retry_advice.take();
        let value = match bridge {
            _ if !prepared.is_sse => {
                let bytes = read_bounded_prepared_upstream_body(&mut prepared, MAX_UPSTREAM_RESPONSE_BYTES, "读取压缩摘要响应失败", probe.as_ref()).await?;
                let value = match serde_json::from_slice::<Value>(&bytes) {
                    Ok(value) => value,
                    Err(_) if bridge == ProtocolBridge::ResponsesToChatCompletions
                        && (bytes.starts_with(b"data:") || bytes.windows(6).any(|window| window == b"\ndata:")) => {
                        parse_chat_completion_sse_bytes(&bytes, model)?
                    }
                    Err(_) if bridge == ProtocolBridge::ResponsesToAnthropicMessages
                        && (bytes.starts_with(b"event:") || bytes.starts_with(b"data:")
                            || bytes.windows(7).any(|window| window == b"\nevent:")
                            || bytes.windows(6).any(|window| window == b"\ndata:")) => {
                        parse_anthropic_message_sse_bytes(&bytes, model)?
                    }
                    Err(error) => return Err(error).context("压缩摘要返回无效 JSON"),
                };
                // 在协议转换前保存失败对象，避免适配器只留下通用解析错误。
                check_gateway_summary_failure(&value)?;
                observe_upstream_response_model(probe.as_ref(), &value);
                match bridge {
                    ProtocolBridge::ResponsesToChatCompletions => chat_completion_to_responses_body_with_tool_bridge(value, model, tool_bridge)?,
                    ProtocolBridge::ResponsesToAnthropicMessages => anthropic_message_to_route_responses_body(&value, model, tool_bridge, route)?,
                    _ => value,
                }
            }
            ProtocolBridge::ResponsesToChatCompletions => read_chat_completions_as_responses(&mut prepared, model, tool_bridge, probe.as_ref()).await?,
            ProtocolBridge::ResponsesToAnthropicMessages => read_anthropic_messages_as_responses(&mut prepared, model, route, tool_bridge, probe.as_ref()).await?,
            _ => {
                let mut accumulator = CompactionAccumulator { ordinary_response: true, ..Default::default() };
                collect_sse_frames(&mut prepared, &mut accumulator, probe.as_ref()).await?;
                accumulator.response.context("压缩摘要未返回完成事件")?
            }
        };
        check_gateway_summary_failure(&value)?;
        let text = value["output"].as_array().into_iter().flatten()
            .filter(|item| item["type"] == "message" && item["role"] == "assistant")
            .flat_map(|item| item["content"].as_array().into_iter().flatten())
            .filter(|part| part["type"] == "output_text")
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>().join("\n");
        anyhow::ensure!(!text.trim().is_empty(), "上游未返回可用的压缩摘要");
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(text.as_bytes());
        let value = json!({"id":format!("resp_codey_{}", crate::uuid::Uuid::new_v4()), "object":"response", "status":"completed", "model":model,
            "output":[{"type":"compaction","id":format!("cmp_codey_{}", crate::uuid::Uuid::new_v4()),"encrypted_content":format!("{CODEY_SUMMARY_PREFIX}{encoded}")}]});
        validate_compaction_result(&value, true)?;
        Ok(value)
    }).await?;
    match result {
        Ok(value) => {
            if let Some(history) = downstream.adapted_history() {
                history.reset_pending_input_for_compaction();
                let output = value["output"]
                    .as_array()
                    .expect("compaction response has output");
                if let Err(error) = history.stage_output(output) {
                    return downstream
                        .write_error(
                            413,
                            "context_budget_exceeded",
                            error.to_string(),
                            Some(route),
                        )
                        .await;
                }
            }
            if stream {
                write_compaction_response_as_events(downstream, &value).await?;
            } else {
                downstream.write_json(200, &value).await?;
            }
            if let Some(history) = downstream.adapted_history() {
                history.commit_response(
                    value["id"]
                        .as_str()
                        .expect("compaction response has an id"),
                );
            }
            if let Some(attempt) = portable_attempt {
                attempt.complete();
            }
            Ok(())
        }
        Err(error) => {
            if error.is::<ContextLengthExceeded>()
                && let Some(attempt) = portable_attempt.as_mut()
            {
                attempt.target_context_rejected();
            }
            write_gateway_compaction_response_error(
                downstream,
                error,
                route,
                phase,
                upstream_request_id.as_deref(),
                retry_advice,
            )
            .await
        }
    }
}

pub(crate) async fn write_validated_compaction<D: ResponsesDownstream + ?Sized>(
    downstream: &mut D,
    response: reqwest::Response,
    format: CompactionResponseFormat,
    stream: bool,
    route: &RouteTarget,
    checkpoint: Option<(PortableHistoryCheckpoint, Arc<Mutex<PortableHistoryCache>>)>,
) -> Result<()> {
    let v2 = matches!(format, CompactionResponseFormat::Responses);
    let probe = downstream.request_log_probe().cloned();
    let result = await_upstream(downstream, async {
        let mut prepared =
            prepare_upstream_response(response, "读取远程压缩响应失败", probe.as_ref()).await?;
        if prepared.is_sse {
            if !v2 {
                anyhow::bail!("旧版压缩端点必须返回 JSON");
            }
            let mut accumulator = CompactionAccumulator::default();
            collect_sse_frames(&mut prepared, &mut accumulator, probe.as_ref()).await?;
            accumulator
                .response
                .ok_or_else(|| anyhow::anyhow!("远程压缩未返回完成事件"))
        } else {
            let bytes = read_bounded_prepared_upstream_body(
                &mut prepared,
                MAX_REQUEST_BYTES,
                "读取远程压缩响应失败",
                probe.as_ref(),
            )
            .await?;
            let mut value: Value =
                serde_json::from_slice(&bytes).context("远程压缩返回无效 JSON")?;
            validate_compaction_result(&value, v2)?;
            if matches!(format, CompactionResponseFormat::CompactToResponses) {
                // 先校验旧接口的完整结果，再补 Responses 终态；output 与密文原样保留。
                value["object"] = json!("response");
                value["status"] = json!("completed");
            }
            Ok(value)
        }
    })
    .await?;
    match result {
        Ok(value) => {
            if stream {
                write_compaction_response_as_events(downstream, &value).await?;
            } else {
                downstream.write_json(200, &value).await?;
            }
            if let Some((checkpoint, cache)) = checkpoint
                && let Some(entry) = checkpoint.finish(&value)
            {
                cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(entry);
            }
            Ok(())
        }
        Err(error) => {
            let timeout = is_upstream_timeout_error(&error);
            let (status, code) = if timeout {
                (504, "compaction_timeout")
            } else if error.is::<ContextLengthExceeded>() {
                (400, CONTEXT_LENGTH_EXCEEDED)
            } else {
                (502, "invalid_compaction_response")
            };
            // 上游断流、超时与本地校验失败此前都只打印最外层上下文，压缩失败
            // 因此难以定位；这里保留脱敏后的完整原因链。
            let detail = sanitize_upstream_error_text(&format!("{error:#}"), route, 512)
                .unwrap_or_else(|| "上游未返回可用的压缩结果".to_string());
            let message = if timeout {
                format!(
                    "远程压缩读取上游响应超时（{detail}），原始会话历史未被 Codey 修改，请稍后重试"
                )
            } else if status == 400 {
                error.to_string()
            } else {
                format!("远程压缩上游响应未能完成：{detail}")
            };
            downstream
                .write_error(status, code, message, Some(route))
                .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn compaction_delivery_transport_finish_uses_the_remaining_cancel_deadline() {
        struct PendingFinish;
        impl ResponsesDownstream for PendingFinish {
            async fn write_error(
                &mut self,
                _: u16,
                _: &str,
                _: String,
                _: Option<&RouteTarget>,
            ) -> Result<()> {
                unreachable!()
            }
            async fn write_json(&mut self, _: u16, _: &Value) -> Result<()> {
                unreachable!()
            }
            async fn start_event_stream(&mut self) -> Result<()> {
                unreachable!()
            }
            async fn write_event(&mut self, _: &Value) -> Result<()> {
                unreachable!()
            }
            async fn finish_event_stream(&mut self) -> Result<()> {
                std::future::pending().await
            }
            async fn proxy_response_with_probe(
                &mut self,
                _: reqwest::Response,
                _: Option<&RouteRequestLogProbe>,
            ) -> Result<()> {
                unreachable!()
            }
        }
        let (cancel, receiver) = tokio::sync::watch::channel(false);
        let started = tokio::time::Instant::now();
        let delivery = await_compaction_operation(receiver.clone(), async {
            begin_compaction_delivery();
            cancel.send_replace(true);
            tokio::task::yield_now().await;
            tokio::time::sleep(COMPACTION_DELIVERY_TIMEOUT * 3 / 4).await;
            Ok(())
        })
        .await
        .unwrap();
        finish_compaction_event_stream(&mut PendingFinish, receiver, delivery.deadline).await;
        assert_eq!(started.elapsed(), COMPACTION_DELIVERY_TIMEOUT);
    }

    fn fernet_token(ciphertext: &[u8]) -> String {
        let mut token = vec![0x80];
        token.extend_from_slice(&1_700_000_000u64.to_be_bytes());
        token.extend_from_slice(&[0x11; 16]);
        token.extend_from_slice(ciphertext);
        token.extend_from_slice(&[0x22; 32]);
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(token)
    }

    fn agent_message(content: Value) -> Value {
        json!({
            "type":"agent_message",
            "id":"amsg_test",
            "author":"/root",
            "recipient":"/root/child",
            "content":content
        })
    }

    #[test]
    fn native_reasoning_normalization_preserves_same_route_history() {
        for encrypted in [None, Some("opaque-state")] {
            let mut reasoning = json!({
                "type":"reasoning", "id":"rs_provider", "summary":[],
                "content":[{"type":"reasoning_text","text":"检查工具结果。Next step 🙂"}]
            });
            if let Some(encrypted) = encrypted {
                reasoning["encrypted_content"] = json!(encrypted);
            }
            let user = json!({"role":"user","content":"continue"});
            for input in [reasoning.clone(), json!([reasoning, user.clone()])] {
                let original = json!({"input":input});
                let mut body = original.clone();
                assert!(!normalize_native_responses_context(&mut body, false));
                assert_eq!(body, original);

                assert!(normalize_native_responses_context(&mut body, true));
                let portable = json!({
                    "type":"reasoning",
                    "id":"rs_provider",
                    "summary":[{"type":"summary_text","text":"检查工具结果。Next step 🙂"}],
                    "content":[]
                });
                assert_eq!(
                    body["input"],
                    if input.is_array() {
                        json!([portable, user])
                    } else {
                        portable
                    }
                );
                assert!(!normalize_native_responses_context(&mut body, true));
            }
        }
    }

    #[test]
    fn route_change_drops_ciphertext_without_visible_reasoning() {
        let mut body = json!({
            "input":[
                {"type":"reasoning","id":"rs_opaque","summary":[],"encrypted_content":"opaque-state"},
                {"role":"user","content":"continue"}
            ]
        });
        assert!(normalize_native_responses_context(&mut body, true));
        assert_eq!(body["input"], json!([{"role":"user","content":"continue"}]));
    }

    #[test]
    fn official_history_preserves_visible_reasoning_without_foreign_state() {
        let official = json!({"type":"reasoning","id":"rs_official","summary":[],"encrypted_content":"official-state"});
        let mut body = json!({"input":[
            {"type":"reasoning","id":"item_summary","summary":[{"type":"summary_text","text":"保留摘要"}],"encrypted_content":"foreign-state","content":[{"type":"reasoning_text","text":"prefer summary"}]},
            {"type":"reasoning","id":"item_text","content":[{"type":"reasoning_text","text":"first"},{"type":"text","text":"second"}]},
            {"type":"reasoning","id":"item_opaque","summary":[],"encrypted_content":"foreign-state"},
            official.clone(),
            {"role":"user","content":"continue"}
        ]});
        assert!(sanitize_official_upstream_history(&mut body));
        assert_eq!(
            body["input"],
            json!([
                {"type":"reasoning","summary":[{"type":"summary_text","text":"保留摘要"}],"content":[]},
                {"type":"reasoning","summary":[{"type":"summary_text","text":"first"},{"type":"summary_text","text":"second"}],"content":[]},
                official,
                {"role":"user","content":"continue"}
            ])
        );
        assert!(!sanitize_official_upstream_history(&mut body));
    }

    #[test]
    fn official_history_keeps_tool_pairing_and_message_content() {
        let mut body = json!({"input":[
            {"type":"message","id":"item_message","role":"assistant","status":"completed","phase":"final_answer","content":[{"type":"output_text","text":"answer","annotations":[]},{"type":"refusal","refusal":"cannot comply"}]},
            {"type":"function_call","id":"item_tool","call_id":"call_original","name":"lookup","arguments":"{}"},
            {"type":"function_call_output","call_id":"call_original","output":"done"}
        ]});
        let call_output = body["input"][2].clone();
        assert!(sanitize_official_upstream_history(&mut body));
        assert_eq!(
            body["input"][0],
            json!({
                "type":"message","role":"assistant","status":"completed","phase":"final_answer","content":[{"type":"output_text","text":"answer","annotations":[]},{"type":"refusal","refusal":"cannot comply"}]
            })
        );
        assert_eq!(
            body["input"][1],
            json!({"type":"function_call","call_id":"call_original","name":"lookup","arguments":"{}"})
        );
        assert_eq!(body["input"][2], call_output);
        assert!(!sanitize_official_upstream_history(&mut body));
    }

    #[test]
    fn official_history_keeps_official_ids_and_unrelated_items() {
        let original = json!({"input":[
            {"type":"message","id":"msg_valid","role":"assistant","content":[{"type":"output_text","text":"answer"}],"status":"completed"},
            {"type":"function_call","id":"fc_valid","call_id":"call_valid"},
            {"type":"function_call","call_id":"call_without_id"},
            {"type":"web_search_call","id":"foreign_search"},
            {"type":"compaction","id":"cmp_valid","encrypted_content":"state"},
            {"type":"item_reference","id":"msg_valid"},
            {"role":"user","content":"hello"},null,17
        ]});
        let mut body = original.clone();
        assert!(!sanitize_official_upstream_history(&mut body));
        assert_eq!(body, original);
    }

    #[test]
    fn official_history_handles_single_items_and_missing_ids() {
        for id in [json!(""), json!("item_foreign")] {
            let mut body = json!({"input":{"type":"reasoning","id":id,"summary":[{"type":"summary_text","text":"visible"}]}});
            assert!(sanitize_official_upstream_history(&mut body));
            assert_eq!(
                body["input"],
                json!({"type":"reasoning","summary":[{"type":"summary_text","text":"visible"}]})
            );
            assert!(!sanitize_official_upstream_history(&mut body));
        }
        let mut opaque = json!({"input":{"type":"reasoning","id":"item_opaque","summary":[],"encrypted_content":"foreign"}});
        assert!(sanitize_official_upstream_history(&mut opaque));
        assert_eq!(opaque["input"], json!([]));
        for original in [
            json!({}),
            json!({"input":"prompt"}),
            json!({"input":null}),
            json!({"input":{"type":"reasoning","summary":[],"encrypted_content":"official-state"}}),
            json!({"input":{"type":"reasoning","id":null,"summary":[],"encrypted_content":"official-state"}}),
            json!({"input":{"type":"reasoning","summary":[{"type":"summary_text","text":"visible"}]}}),
        ] {
            let mut body = original.clone();
            assert!(!sanitize_official_upstream_history(&mut body));
            assert_eq!(body, original);
        }
    }

    #[test]
    fn reasoning_replay_prefers_summary_text_over_the_placeholder() {
        let mut body = json!({
            "input":[{
                "type":"reasoning",
                "id":"rs_summary",
                "summary":[{"type":"summary_text","text":"先看文件，再调用工具"}],
                "content":[]
            }]
        });
        assert!(fill_missing_reasoning_text(&mut body));
        assert_eq!(
            body["input"][0]["content"],
            json!([{"type":"reasoning_text","text":"先看文件，再调用工具"}])
        );
        assert_eq!(
            body["input"][0]["summary"][0]["text"],
            "先看文件，再调用工具"
        );
    }

    #[test]
    fn deepseek_hosts_replay_reasoning_text_before_the_first_send() {
        assert!(upstream_replays_reasoning_text(
            "https://api.deepseek.com/v1/responses"
        ));
        assert!(upstream_replays_reasoning_text("wss://api.deepseek.com/v1"));
        assert!(!upstream_replays_reasoning_text(
            "https://relay.example/v1/responses"
        ));
        assert!(!upstream_replays_reasoning_text(
            "https://notdeepseek.com/v1"
        ));
        assert!(should_replay_reasoning_text(
            false,
            ProtocolBridge::ResponsesToChatCompletions,
            ResponsesRequestKind::Create,
            false,
            "https://api.deepseek.com/v1/chat/completions",
        ));
        assert!(!should_replay_reasoning_text(
            false,
            ProtocolBridge::ResponsesToChatCompletions,
            ResponsesRequestKind::Create,
            false,
            "https://api.moonshot.cn/v1/chat/completions",
        ));
    }

    #[test]
    fn chat_conversion_keeps_reasoning_summary_only_after_it_is_restored() {
        let body = json!({
            "model": "deepseek-reasoner",
            "input": [
                {
                    "type": "reasoning",
                    "id": "rs_summary",
                    "summary": [
                        {"type": "summary_text", "text": "先看文件"},
                        {"type": "summary_text", "text": "再调用工具"}
                    ],
                    "content": []
                },
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "完成"}]
                },
                {"role": "user", "content": "继续"}
            ]
        });
        let converted = ProtocolBridge::ResponsesToChatCompletions
            .convert_responses_body(&body)
            .unwrap()
            .unwrap();
        assert!(
            converted.body["messages"][0]
                .get("reasoning_content")
                .is_none()
        );
        assert_eq!(converted.body["messages"][0]["content"], "完成");
        assert_eq!(
            converted.chat_reasoning_summaries,
            vec![Some("先看文件\n再调用工具".to_string())]
        );

        let mut restored = body;
        assert!(restore_reasoning_text_from_summary(&mut restored));
        let converted = ProtocolBridge::ResponsesToChatCompletions
            .convert_responses_body(&restored)
            .unwrap()
            .unwrap();
        assert_eq!(
            converted.body["messages"][0]["reasoning_content"],
            "先看文件\n再调用工具"
        );
        assert_eq!(converted.body["messages"][0]["content"], "完成");
        assert!(converted.chat_reasoning_summaries.is_empty());
        assert!(!restore_reasoning_text_from_summary(&mut restored));
    }

    #[test]
    fn chat_retry_uses_saved_summaries_and_does_not_leak_across_turns() {
        let converted = ProtocolBridge::ResponsesToChatCompletions
            .convert_responses_body(&json!({
                "model": "provider-model",
                "input": [
                    {
                        "type": "reasoning",
                        "summary": [{"type": "summary_text", "text": "先看文件"}],
                        "content": []
                    },
                    {
                        "type": "reasoning",
                        "summary": [{"type": "summary_text", "text": "再核对"}],
                        "content": [{"type": "reasoning_text", "text": "完整推理"}]
                    },
                    {"type": "message", "role": "assistant", "content": "第一轮"},
                    {"role": "user", "content": "继续"},
                    {
                        "type": "reasoning",
                        "summary": [{"type": "summary_text", "text": "上一回合的摘要"}],
                        "content": []
                    },
                    {"role": "user", "content": "换个问题"},
                    {"type": "message", "role": "assistant", "content": "第二轮"},
                    {
                        "type": "reasoning",
                        "summary": [{"type": "summary_text", "text": "调用工具"}],
                        "content": []
                    },
                    {"type": "function_call", "call_id": "call-1", "name": "lookup", "arguments": "{}"}
                ]
            }))
            .unwrap()
            .unwrap();
        assert_eq!(
            converted.body["messages"][0]["reasoning_content"],
            "完整推理"
        );
        assert_eq!(
            converted.chat_reasoning_summaries,
            vec![None, Some("调用工具".to_string())]
        );
        let mut retry = converted.body.clone();
        assert!(fill_missing_reasoning_text_with_chat_summaries(
            &mut retry,
            &converted.chat_reasoning_summaries,
        ));
        assert_eq!(retry["messages"][0]["reasoning_content"], "完整推理");
        assert_eq!(retry["messages"][1]["role"], "user");
        assert_eq!(retry["messages"][3]["content"], "第二轮");
        assert_eq!(
            retry["messages"][3]["reasoning_content"],
            "(thinking unavailable)"
        );
        assert_eq!(retry["messages"][4]["reasoning_content"], "调用工具");
        assert_eq!(retry["messages"][4]["tool_calls"][0]["id"], "call-1");
        assert!(!fill_missing_reasoning_text_with_chat_summaries(
            &mut retry,
            &converted.chat_reasoning_summaries,
        ));
    }

    #[test]
    fn missing_reasoning_text_gets_placeholder() {
        let mut body = json!({
            "input":[
                {"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"opaque"},
                {"type":"reasoning","id":"rs_2","summary":[],"encrypted_content":"opaque",
                 "content":[{"type":"reasoning_text","text":"真实明文"}]},
                {"type":"reasoning","id":"rs_3","summary":[],"encrypted_content":"opaque","content":[]},
                {"role":"user","content":[{"type":"input_text","text":"继续"}]}
            ]
        });
        assert!(fill_missing_reasoning_text(&mut body));
        assert_eq!(
            body["input"][0]["content"],
            json!([{"type":"reasoning_text","text":MISSING_REASONING_TEXT_PLACEHOLDER}])
        );
        assert_eq!(
            body["input"][1]["content"],
            json!([{"type":"reasoning_text","text":"真实明文"}])
        );
        assert_eq!(
            body["input"][2]["content"],
            json!([{"type":"reasoning_text","text":MISSING_REASONING_TEXT_PLACEHOLDER}])
        );
        assert_eq!(
            body["input"][3],
            json!({"role":"user","content":[{"type":"input_text","text":"继续"}]})
        );
        // 补齐后的请求再次经过时保持字节不变。
        assert!(!fill_missing_reasoning_text(&mut body));
    }

    #[test]
    fn blank_reasoning_text_is_replaced_and_other_inputs_are_kept() {
        let mut single = json!({
            "input":{"type":"reasoning","id":"rs_1","summary":[],
                     "content":[{"type":"reasoning_text","text":"   "}]}
        });
        assert!(fill_missing_reasoning_text(&mut single));
        assert_eq!(
            single["input"]["content"],
            json!([{"type":"reasoning_text","text":MISSING_REASONING_TEXT_PLACEHOLDER}])
        );

        let mut text_plaintext = json!({
            "input":[{"type":"reasoning","id":"rs_2","summary":[],
                      "content":[{"type":"text","text":"第三方明文"}]}]
        });
        assert!(!fill_missing_reasoning_text(&mut text_plaintext));

        let mut plain = json!({"input":"没有 reasoning 项"});
        let original = plain.clone();
        assert!(!fill_missing_reasoning_text(&mut plain));
        assert_eq!(plain, original);
    }

    #[test]
    fn stripped_assistant_turn_gets_a_reasoning_placeholder() {
        let mut body = json!({
            "input":[
                {"type":"message","role":"assistant","content":[{"type":"output_text","text":"先看文件"}]},
                {"type":"function_call","call_id":"call-1","name":"lookup","arguments":"{}"},
                {"type":"function_call_output","call_id":"call-1","output":"done"},
                {"type":"function_call","call_id":"call-2","name":"lookup","arguments":"{}"},
                {"role":"user","content":[{"type":"input_text","text":"继续"}]},
                {"type":"message","role":"assistant","content":[{"type":"output_text","text":"第二轮"}]}
            ]
        });
        assert!(fill_missing_reasoning_text(&mut body));
        assert_eq!(body["input"][0]["type"], "reasoning");
        assert_eq!(
            body["input"][0]["content"],
            json!([{"type":"reasoning_text","text":MISSING_REASONING_TEXT_PLACEHOLDER}])
        );
        assert_eq!(body["input"][1]["type"], "message");
        assert_eq!(body["input"][3]["type"], "function_call_output");
        assert_eq!(body["input"][4]["type"], "function_call");
        assert_eq!(body["input"][6]["type"], "reasoning");
        assert_eq!(
            body["input"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|item| item["type"] == "reasoning")
                .count(),
            2
        );
        assert!(!fill_missing_reasoning_text(&mut body));

        let error = br#"{"error":{"message":"{\"code\":11155,\"msg\":\"the reasoning content from the previous turn must be passed back in thinking mode\",\"extError\":{\"code\":\"reasoning_content_missing\"}}","type":"invalid_request_error"}}"#;
        assert!(requires_reasoning_text_fallback(error));
        assert!(!requires_reasoning_text_fallback(
            br#"{"error":{"message":"quota exceeded"}}"#
        ));
    }

    #[test]
    fn chat_assistant_messages_get_reasoning_content_placeholder() {
        let mut body = json!({
            "messages":[
                {"role":"user","content":"继续"},
                {"role":"assistant","content":"先看文件"},
                {"role":"assistant","content":"已有推理","reasoning_content":"真实明文"},
                {"role":"assistant","content":"空白","reasoning_content":"  "}
            ]
        });
        assert!(fill_missing_reasoning_text(&mut body));
        assert_eq!(
            body["messages"][1]["reasoning_content"],
            MISSING_REASONING_TEXT_PLACEHOLDER
        );
        assert_eq!(body["messages"][2]["reasoning_content"], "真实明文");
        assert_eq!(
            body["messages"][3]["reasoning_content"],
            MISSING_REASONING_TEXT_PLACEHOLDER
        );
        assert!(body["messages"][0].get("reasoning_content").is_none());
        assert!(!fill_missing_reasoning_text(&mut body));
    }

    #[test]
    fn plaintext_agent_payloads_become_visible_text_without_route_change() {
        let task = "只读冒烟任务（第 1 轮）。禁止派生任何子代理。";
        let mut body = json!({
            "input":[
                {"role":"user","content":"continue"},
                agent_message(json!([
                    {"type":"input_text","text":"Message Type: NEW_TASK\nPayload:\n"},
                    {"type":"encrypted_content","encrypted_content":task}
                ]))
            ]
        });
        let expected_content = json!([
            {"type":"input_text","text":"Message Type: NEW_TASK\nPayload:\n"},
            {"type":"input_text","text":task}
        ]);

        assert!(normalize_native_responses_context(&mut body, false));
        assert_eq!(body["input"][1]["content"], expected_content);
        assert_eq!(
            body["input"][0],
            json!({"role":"user","content":"continue"})
        );
        assert!(!normalize_native_responses_context(&mut body, false));

        // 线路切换会额外丢弃 reasoning，但已经改写的任务正文保持不变。
        assert!(!normalize_native_responses_context(&mut body, true));
        assert_eq!(body["input"][1]["content"], expected_content);
    }

    #[test]
    fn third_party_agent_messages_replay_as_standard_messages() {
        let task = "只读调查员工同步逻辑，不修改文件。";
        let followup = "补充报告匹配字段。";
        let answer = "已确认按员工工号匹配。";
        let sealed = fernet_token(&[0x55; 16]);
        let mut body = json!({"input":[
            agent_message(json!([
                {"type":"input_text","text":"Message Type: NEW_TASK\nTask name: /root/child\nPayload:\n"},
                {"type":"encrypted_content","encrypted_content":task}
            ])),
            agent_message(json!([
                {"type":"input_text","text":"Message Type: MESSAGE\nTask name: /root/child\nPayload:\n"},
                {"type":"encrypted_content","encrypted_content":followup}
            ])),
            {
                "type":"agent_message",
                "id":"amsg_answer",
                "author":"/root/child",
                "recipient":"/root",
                "content":[
                    {"type":"output_text","text":"Message Type: FINAL_ANSWER\nTask name: /root/child\nPayload:\n"},
                    {"type":"encrypted_content","encrypted_content":answer}
                ]
            },
            agent_message(json!([
                {"type":"input_text","text":"Message Type: NEW_TASK\nPayload:\n"},
                {"type":"encrypted_content","encrypted_content":sealed}
            ]))
        ]});
        assert!(normalize_native_responses_context(&mut body, false));
        let sealed_item = body["input"][3].clone();

        assert!(replay_third_party_agent_messages(&mut body));
        assert_eq!(
            body["input"][0],
            json!({
                "type":"message",
                "role":"user",
                "content":[
                    {"type":"input_text","text":"Message Type: NEW_TASK\nTask name: /root/child\nPayload:\n"},
                    {"type":"input_text","text":task}
                ]
            })
        );
        assert_eq!(body["input"][1]["type"], "message");
        assert_eq!(body["input"][1]["role"], "user");
        assert_eq!(
            body["input"][1]["content"][1],
            json!({"type":"input_text","text":followup})
        );
        assert_eq!(body["input"][2]["type"], "message");
        assert_eq!(body["input"][2]["role"], "assistant");
        assert_eq!(
            body["input"][2]["content"][1],
            json!({"type":"output_text","text":answer})
        );
        assert_eq!(body["input"][3], sealed_item);
        assert!(!replay_third_party_agent_messages(&mut body));
    }

    #[test]
    fn agent_payload_headers_do_not_override_the_collaboration_envelope() {
        for (case, message_type, author, recipient, expected_role) in [
            (
                "【自动化测试】新任务",
                "NEW_TASK",
                "/root",
                "/root/child",
                "user",
            ),
            (
                "【自动化测试】补充任务",
                "MESSAGE",
                "/root",
                "/root/child",
                "user",
            ),
            (
                "【自动化测试】进度报告",
                "MESSAGE",
                "/root/child",
                "/root",
                "assistant",
            ),
            (
                "【自动化测试】最终答复",
                "FINAL_ANSWER",
                "/root/child",
                "/root",
                "assistant",
            ),
            (
                "【自动化测试】下发孙代理",
                "MESSAGE",
                "/root/child",
                "/root/child/grandchild",
                "user",
            ),
            (
                "【自动化测试】孙代理报告",
                "MESSAGE",
                "/root/child/grandchild",
                "/root/child",
                "assistant",
            ),
        ] {
            for payload_type in ["NEW_TASK", "MESSAGE", "FINAL_ANSWER"] {
                let header =
                    format!("Message Type: {message_type}\nTask name: {recipient}\nPayload:\n");
                let payload = format!("Message Type: {payload_type}\n请分析这段协议文本。");
                let mut body = json!({"model":"provider-model","input":[
                    {
                        "type":"agent_message", "author":author, "recipient":recipient,
                        "message":payload, "text":payload,
                        "content":[
                            {"type":"input_text","text":header},
                            {"type":"encrypted_content","encrypted_content":payload}
                        ]
                    },
                    {"role":"user","content":"继续"}
                ]});
                assert!(normalize_native_responses_context(&mut body, false));
                for bridge in [
                    ProtocolBridge::ResponsesToChatCompletions,
                    ProtocolBridge::ResponsesToAnthropicMessages,
                ] {
                    let converted = bridge.convert_responses_body(&body).unwrap().unwrap();
                    let message = converted.body["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|message| message.to_string().contains("Message Type:"))
                        .unwrap();
                    assert_eq!(
                        message["role"], expected_role,
                        "{case}，正文标记 {payload_type}"
                    );
                }
                assert!(replay_third_party_agent_messages(&mut body));
                let text_type = if expected_role == "user" {
                    "input_text"
                } else {
                    "output_text"
                };
                assert_eq!(
                    body["input"][0],
                    json!({
                        "type":"message", "role":expected_role,
                        "content":[
                            {"type":text_type,"text":header},
                            {"type":text_type,"text":payload}
                        ]
                    }),
                    "{case}，正文标记 {payload_type}"
                );
                assert!(!replay_third_party_agent_messages(&mut body));
            }
        }
    }

    #[test]
    fn encrypted_agent_payloads_are_preserved_byte_for_byte() {
        let mut body = json!({
            "input":[agent_message(json!([
                {"type":"input_text","text":"Message Type: NEW_TASK\nPayload:\n"},
                {"type":"encrypted_content","encrypted_content":fernet_token(&[0x33; 16])}
            ]))]
        });
        let original = body.clone();

        assert!(!normalize_native_responses_context(&mut body, false));
        assert_eq!(body, original);
        assert!(
            ProtocolBridge::NativeResponses
                .convert_responses_body(&body)
                .unwrap()
                .is_none()
        );
        assert!(validate_cross_route_context(&body).is_ok());
    }

    #[test]
    fn adapted_agent_payloads_reject_encrypted_tasks_without_exposing_them() {
        let token = fernet_token(&[0x33; 16]);
        let part = json!({"type":"encrypted_content","encrypted_content":token});
        for content in [
            part.clone(),
            json!([
                {"type":"input_text","text":"Message Type: NEW_TASK\nPayload:\n"},
                part
            ]),
        ] {
            let item = agent_message(content);
            for input in [item.clone(), json!([item])] {
                let mut body = json!({"model":"model","input":input});
                let original = body.clone();
                assert!(!normalize_encrypted_agent_payloads(&mut body));
                for bridge in [
                    ProtocolBridge::ResponsesToChatCompletions,
                    ProtocolBridge::ResponsesToAnthropicMessages,
                ] {
                    let error = bridge
                        .convert_responses_body(&body)
                        .err()
                        .unwrap()
                        .to_string();
                    assert!(error.contains("context_not_portable"));
                    assert!(!error.contains(&token));
                }
                assert_eq!(body, original);
            }
        }
    }

    #[test]
    fn adapted_agent_payloads_preserve_recovered_plaintext() {
        let task = "检查测试结果并报告问题";
        let mut body = json!({"model":"model","input":[agent_message(json!([
            {"type":"input_text","text":"Message Type: NEW_TASK\nPayload:\n"},
            {"type":"encrypted_content","encrypted_content":task}
        ]))]});
        assert!(normalize_encrypted_agent_payloads(&mut body));
        for bridge in [
            ProtocolBridge::ResponsesToChatCompletions,
            ProtocolBridge::ResponsesToAnthropicMessages,
        ] {
            let converted = bridge.convert_responses_body(&body).unwrap().unwrap();
            assert!(converted.body["messages"].to_string().contains(task));
        }
    }

    #[test]
    fn adapted_agent_payloads_allow_unrelated_opaque_state() {
        let token = fernet_token(&[0x44; 16]);
        let body = json!({"model":"model","input":[
            {"type":"reasoning","encrypted_content":token,
             "content":[{"type":"encrypted_content","encrypted_content":token}]},
            {"role":"user","content":[
                {"type":"input_text","text":"continue"},
                {"type":"encrypted_content","encrypted_content":token}
            ]}
        ]});
        for bridge in [
            ProtocolBridge::ResponsesToChatCompletions,
            ProtocolBridge::ResponsesToAnthropicMessages,
        ] {
            assert!(bridge.convert_responses_body(&body).is_ok());
        }
    }

    #[test]
    fn empty_or_unreadable_agent_payloads_are_dropped() {
        for payload in [json!(""), json!("   "), json!(17), json!(null)] {
            let mut body = json!({"input":[agent_message(json!([
                {"type":"input_text","text":"Message Type: NEW_TASK\nPayload:\n"},
                {"type":"encrypted_content","encrypted_content":payload}
            ]))]});
            assert!(normalize_native_responses_context(&mut body, false));
            assert_eq!(
                body["input"][0]["content"],
                json!([{"type":"input_text","text":"Message Type: NEW_TASK\nPayload:\n"}])
            );
        }
    }

    #[test]
    fn single_object_agent_content_keeps_the_rewritten_payload() {
        let mut plaintext = json!({
            "input":[agent_message(json!({
                "type":"encrypted_content","encrypted_content":"独立验证任务：只读。"
            }))]
        });
        assert!(normalize_native_responses_context(&mut plaintext, false));
        // 单个对象形态只替换内容本身，不额外改变内容结构。
        assert_eq!(
            plaintext["input"][0]["content"],
            json!({"type":"input_text","text":"独立验证任务：只读。"})
        );

        let mut empty = json!({
            "input":[agent_message(json!({"type":"encrypted_content","encrypted_content":""}))]
        });
        assert!(normalize_native_responses_context(&mut empty, false));
        assert!(empty["input"][0].get("content").is_none());
    }

    #[test]
    fn non_agent_items_keep_their_encrypted_state() {
        let mut body = json!({
            "input":[
                {"type":"reasoning","id":"rs_1","encrypted_content":"第三方线路的推理状态"},
                {"role":"user","content":[{"type":"encrypted_content","encrypted_content":"未识别的普通内容"}]}
            ]
        });
        let original = body.clone();

        assert!(!normalize_native_responses_context(&mut body, false));
        assert_eq!(body, original);
    }

    #[test]
    fn cross_route_context_rejects_nested_item_reference() {
        let body = json!({
            "input": [{
                "role": "assistant",
                "content": [{"type": "output_text", "annotations": [{"type": "item_reference"}]}]
            }]
        });
        assert!(validate_cross_route_context(&body).is_err());
    }

    #[test]
    fn compaction_exclusion_keys_isolate_shared_session_threads_and_subagent_fallbacks() {
        let make_request = |headers: Vec<(&str, &str)>| HttpRequest {
            method: "POST".into(),
            path: "/v1/responses".into(),
            headers: headers
                .into_iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            body: Vec::new(),
            _body_budget_permit: None,
        };
        let body = json!({"model":"gpt-5","input":[{"type":"compaction_trigger"}]});
        let other_body = json!({"model":"gpt-5","input":[{"role":"user","content":"other"},{"type":"compaction_trigger"}]});

        assert_eq!(
            compaction_exclusion_keys(
                &make_request(vec![("thread-id", "parent"), ("session-id", "parent")]),
                &body,
            )
            .unwrap(),
            vec!["thread-id:parent"]
        );
        assert_eq!(
            compaction_exclusion_keys(
                &make_request(vec![
                    ("thread-id", "child"),
                    ("session-id", "parent"),
                    ("x-codex-parent-thread-id", "parent"),
                    ("x-openai-subagent", "collab_spawn"),
                ]),
                &body,
            )
            .unwrap(),
            vec!["thread-id:child"]
        );
        assert_eq!(
            compaction_exclusion_keys(&make_request(vec![("session-id", "parent")]), &body)
                .unwrap(),
            vec!["thread-id:parent"]
        );

        let expected_hash = format!(
            "compact-input:{:x}",
            Sha256::digest(serde_json::to_vec(&body).unwrap())
        );
        for headers in [
            vec![
                ("session-id", "parent"),
                ("x-openai-subagent", "collab_spawn"),
            ],
            vec![
                ("session-id", "parent"),
                ("x-codex-parent-thread-id", "parent"),
            ],
            vec![("thread-id", " "), ("session-id", "parent")],
            vec![("thread-id", "child\ninvalid"), ("session-id", "parent")],
        ] {
            assert_eq!(
                compaction_exclusion_keys(&make_request(headers.clone()), &body).unwrap(),
                vec![expected_hash.clone()],
                "{headers:?}"
            );
            assert_ne!(
                compaction_exclusion_keys(&make_request(headers), &other_body).unwrap(),
                vec![expected_hash.clone()]
            );
        }
    }

    #[test]
    fn compaction_guard_releases_on_failure_and_serializes_overlapping_sessions() {
        let bindings = Arc::new(Mutex::new(RouteBindings::default()));
        let guard =
            CompactionGuard::acquire(&bindings, vec!["thread:a".into(), "session:a".into()])
                .unwrap();
        assert!(CompactionGuard::acquire(&bindings, vec!["session:a".into()]).is_err());
        let other = CompactionGuard::acquire(&bindings, vec!["thread:b".into()]).unwrap();
        drop(guard);
        assert!(CompactionGuard::acquire(&bindings, vec!["thread:a".into()]).is_ok());
        drop(other);
        assert!(bindings.lock().unwrap().compacting.is_empty());
    }

    #[test]
    fn compaction_rejects_explicit_failure_for_both_protocol_versions() {
        let output = json!([
            {"type":"message","role":"user","content":"retained history"},
            {"type":"compaction","encrypted_content":"opaque"}
        ]);
        let legacy = json!({"object":"response.compaction","output":output});
        assert!(validate_compaction_result(&legacy, false).is_ok());
        assert!(validate_compaction_result(&legacy, true).is_err());
        for v2 in [false, true] {
            let completed = json!({"status":"completed","error":null,"output":output});
            assert!(validate_compaction_result(&completed, v2).is_ok());
            for status in ["failed", "incomplete", "in_progress", "cancelled"] {
                let failed = json!({"status":status,"output":output});
                assert!(
                    validate_compaction_result(&failed, v2).is_err(),
                    "accepted {status}, v2={v2}"
                );
            }
            let failed = json!({
                "status":"completed","output":output,
                "error":{"code":"server_error","message":"failed"}
            });
            assert!(
                validate_compaction_result(&failed, v2).is_err(),
                "accepted error, v2={v2}"
            );
        }
    }

    #[test]
    fn compaction_candidate_requires_complete_single_nonempty_snapshot() {
        let valid = json!({"status":"completed","output":[{"type":"compaction","encrypted_content":"opaque"}]});
        assert!(validate_compaction_result(&valid, true).is_ok());
        for invalid in [
            json!({"output":[]}),
            json!({"status":"incomplete","output":valid["output"]}),
            json!({"status":"completed","output":[{"type":"compaction","encrypted_content":""}]}),
            json!({"status":"completed","output":[valid["output"][0],valid["output"][0]]}),
            json!({"status":"completed","output":[{"type":"message","content":"summary"}]}),
        ] {
            assert!(validate_compaction_result(&invalid, true).is_err());
        }
        let mut accumulator = CompactionAccumulator::default();
        assert!(parse_sse_frames(b"data: [DONE]\n\n", &mut accumulator).is_err());
        assert!(!accumulator.finished());
        let failure = json!({"type":"response.failed","response":{"error":{"code":"context_length_exceeded"}}});
        assert!(
            accumulator
                .ingest_frame(&failure.to_string(), false)
                .unwrap_err()
                .is::<ContextLengthExceeded>()
        );
        let oversized = json!({"status":"completed","output":[{"type":"compaction","encrypted_content":"x".repeat(MAX_REQUEST_BYTES)}]});
        assert!(validate_compaction_result(&oversized, true).is_err());
    }

    #[test]
    fn compaction_sse_restores_done_items_only_after_successful_completion() {
        let item = json!({"type":"compaction","encrypted_content":"opaque"});
        let message = json!({"type":"message","role":"user","content":[]});
        for response in [json!({"id":"resp"}), json!({"id":"resp","output":[]})] {
            let mut accumulator = CompactionAccumulator::default();
            // Preserve output order even when done events arrive out of order.
            for (index, value) in [(1, &item), (0, &message)] {
                accumulator.ingest_frame(&json!({"type":"response.output_item.done","output_index":index,"item":value}).to_string(), false).unwrap();
            }
            assert!(!accumulator.finished());
            accumulator
                .ingest_frame(
                    &json!({"type":"response.completed","response":response}).to_string(),
                    false,
                )
                .unwrap();
            let result = accumulator.response.unwrap();
            assert_eq!(result["status"], "completed");
            assert_eq!(result["output"], json!([message, item]));
        }
        for (event_type, items, terminal) in [
            (
                "response.output_item.added",
                vec![item.clone()],
                json!({"type":"response.completed","response":{"output":[]}}),
            ),
            (
                "response.output_item.done",
                vec![item.clone(), item.clone()],
                json!({"type":"response.completed","response":{"output":[]}}),
            ),
            (
                "response.output_item.done",
                vec![json!({"type":"compaction","encrypted_content":""})],
                json!({"type":"response.completed","response":{"output":[]}}),
            ),
            (
                "response.output_item.done",
                vec![item.clone()],
                json!({"type":"response.incomplete","response":{}}),
            ),
            (
                "response.output_item.done",
                vec![item.clone()],
                json!({"type":"response.completed","response":null}),
            ),
            (
                "response.output_item.done",
                vec![item.clone()],
                json!({"type":"response.completed","response":{"output":[message]}}),
            ),
        ] {
            let mut accumulator = CompactionAccumulator::default();
            for (index, value) in items.iter().enumerate() {
                accumulator
                    .ingest_frame(
                        &json!({"type":event_type,"output_index":index,"item":value}).to_string(),
                        false,
                    )
                    .unwrap();
            }
            assert!(
                accumulator
                    .ingest_frame(&terminal.to_string(), false)
                    .is_err()
            );
            assert!(!accumulator.finished());
        }
        let mut accumulator = CompactionAccumulator::default();
        accumulator
            .ingest_frame(
                &json!({"type":"response.completed","response":{"output":[item]}}).to_string(),
                false,
            )
            .unwrap();
        assert!(accumulator.finished());
    }

    #[test]
    fn compaction_sse_rejects_conflicting_or_missing_output_items() {
        let item = json!({"type":"compaction","encrypted_content":"opaque"});
        let done = |index, item: Value| {
            json!({"type":"response.output_item.done","output_index":index,"item":item}).to_string()
        };
        let complete = json!({"type":"response.completed","response":{"output":[]}}).to_string();
        let mut duplicate = CompactionAccumulator::default();
        duplicate
            .ingest_frame(&done(0, item.clone()), false)
            .unwrap();
        duplicate
            .ingest_frame(&done(0, item.clone()), false)
            .unwrap();
        assert!(
            duplicate
                .ingest_frame(&done(0, json!({"type":"message"})), false)
                .is_err()
        );
        let mut missing = CompactionAccumulator::default();
        missing.ingest_frame(&done(1, item.clone()), false).unwrap();
        assert!(missing.ingest_frame(&complete, false).is_err());
        let mut unfinished = CompactionAccumulator::default();
        unfinished.ingest_frame(&done(0, item), false).unwrap();
        unfinished.ingest_frame(&json!({"type":"response.output_item.added","output_index":1,"item":{"type":"message"}}).to_string(), false).unwrap();
        assert!(unfinished.ingest_frame(&complete, false).is_err());
    }

    #[test]
    fn compaction_tool_parts_do_not_restore_filtered_ciphertext() {
        for mixed in [
            json!([{"type":"encrypted_content","encrypted_content":"secret"},{"type":"unknown","value":1}]),
            json!([17,{"type":"encrypted_content","encrypted_content":"secret"}]),
            json!([{"type":"text","text":"visible"},{"custom":"json"}]),
            json!([{"type":"compaction","encrypted_content":"secret"}]),
        ] {
            assert!(responses_tool_output_content(&mixed).is_err());
        }
        assert!(
            responses_tool_output_content(&json!({"type":"custom_json","value":17}))
                .unwrap()
                .is_none()
        );
        assert_eq!(responses_tool_output_content(&json!([{"type":"text","text":"visible"},{"type":"reasoning","encrypted_content":"secret"}])).unwrap().unwrap().0, "visible");
    }

    #[test]
    fn compaction_context_errors_survive_json_and_stream_adapters() {
        for error in [
            json!({"error":{"code":"context_length_exceeded","message":"limit"}}),
            json!({"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 100 > 50"}}),
        ] {
            assert!(
                check_context_length_error(&error)
                    .unwrap_err()
                    .is::<ContextLengthExceeded>()
            );
            assert!(
                ChatSseAccumulator::new("model")
                    .ingest(&error)
                    .unwrap_err()
                    .is::<ContextLengthExceeded>()
            );
            assert!(
                AnthropicSseAccumulator::new("model")
                    .ingest(&error)
                    .unwrap_err()
                    .is::<ContextLengthExceeded>()
            );
            assert!(
                chat_completion_to_responses_body(error.clone(), "model")
                    .unwrap_err()
                    .is::<ContextLengthExceeded>()
            );
            assert!(
                anthropic_message_to_responses_body(&error, "model")
                    .unwrap_err()
                    .is::<ContextLengthExceeded>()
            );
        }
        assert!(!is_context_length_error(
            &json!({"error":{"message":"image too large","code":"invalid_request_error"}})
        ));
    }
}
