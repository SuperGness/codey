use super::*;

#[cfg(test)]
pub(crate) fn chat_completion_to_responses_body(chat: Value, model: &str) -> Result<Value> {
    let tool_bridge = ResponsesToolBridge::default();
    chat_completion_to_responses_body_with_tool_bridge(chat, model, &tool_bridge)
}

pub(crate) fn chat_completion_to_responses_body_with_tool_bridge(
    mut chat: Value,
    model: &str,
    tool_bridge: &ResponsesToolBridge,
) -> Result<Value> {
    check_upstream_stream_failure(&chat)?;
    let response_id = chat
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("resp_codey_{}", Uuid::new_v4()));
    let created_at = chat
        .get("created")
        .and_then(Value::as_i64)
        .unwrap_or_else(current_unix_timestamp);
    let choice = chat
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow::anyhow!("Chat Completions 响应缺少 choices[0]"))?;
    let message = choice
        .get("message")
        .or_else(|| choice.get("delta"))
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow::anyhow!("Chat Completions 响应缺少 assistant message"))?;
    let text = message
        .get("content")
        .map(chat_message_content_text)
        .unwrap_or_default();
    let refusal = message
        .get("refusal")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let annotations = chat_message_annotations(message);
    let mut output = Vec::new();
    if let Some(reasoning) = message.get("reasoning_content").and_then(Value::as_str) {
        output.push(chat_reasoning_item(
            &format!("rs_codey_{}", Uuid::new_v4()),
            reasoning,
            "completed",
        ));
    }
    if !text.is_empty() || !refusal.is_empty() {
        let mut content = Vec::new();
        if !text.is_empty() {
            content.push(json!({
                "type": "output_text",
                "text": text,
                "annotations": annotations
            }));
        }
        if !refusal.is_empty() {
            content.push(json!({"type":"refusal","refusal":refusal}));
        }
        output.push(json!({
            "id": format!("msg_codey_{}", Uuid::new_v4()),
            "type": "message",
            "status": "completed",
            "role": "assistant",
            "content": content,
        }));
    }
    if let Some(tool_calls) = message
        .get("tool_calls")
        .filter(|tool_calls| !tool_calls.is_null())
    {
        append_chat_tool_calls_to_responses_output(tool_calls, &mut output, tool_bridge)?;
    }
    if let Some(function_call) = message
        .get("function_call")
        .filter(|function_call| !function_call.is_null())
    {
        append_legacy_chat_function_call_to_responses_output(
            function_call,
            &mut output,
            tool_bridge,
        )?;
    }
    if output.is_empty() {
        output.push(json!({
            "id": format!("msg_codey_{}", Uuid::new_v4()),
            "type": "message",
            "status": "completed",
            "role": "assistant",
            "content": [{
                "type": "output_text",
                "text": "",
                "annotations": []
            }]
        }));
    }
    let finish_reason = choice.get("finish_reason").and_then(Value::as_str);
    let incomplete_reason = match finish_reason {
        Some("length") => Some("max_output_tokens"),
        Some("content_filter") => Some("content_filter"),
        _ => None,
    };
    let status = if incomplete_reason.is_some() {
        "incomplete"
    } else {
        "completed"
    };
    let mut response = json!({
        "id": response_id,
        "object": "response",
        "created_at": created_at,
        "status": status,
        "model": model,
        "output": output,
        "output_text": text,
        "error": Value::Null,
        "incomplete_details": incomplete_reason.map(|reason| json!({"reason":reason})),
    });
    if let Some(usage) = chat
        .as_object_mut()
        .and_then(|object| object.remove("usage"))
        .and_then(|usage| chat_usage_to_responses_usage(&usage))
    {
        response
            .as_object_mut()
            .expect("Responses wrapper must be an object")
            .insert("usage".to_string(), usage);
    }
    Ok(response)
}

pub(crate) fn chat_reasoning_item(id: &str, text: &str, status: &str) -> Value {
    json!({
        "id":id, "type":"reasoning", "status":status, "summary":[],
        "content":[{"type":"reasoning_text", "text":text}],
    })
}

pub(crate) fn append_chat_tool_calls_to_responses_output(
    tool_calls: &Value,
    output: &mut Vec<Value>,
    tool_bridge: &ResponsesToolBridge,
) -> Result<()> {
    if tool_calls.is_null() {
        return Ok(());
    }
    let tool_calls = tool_calls
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("Chat message.tool_calls 必须是数组"))?;
    for tool_call in tool_calls {
        let object = tool_call
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("Chat tool_call 必须是对象"))?;
        let call_type = object
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("function");
        if call_type != "function" {
            anyhow::bail!("Chat tool_call 类型 {call_type} 不能转换为 Responses item");
        }
        let function = object
            .get("function")
            .and_then(Value::as_object)
            .ok_or_else(|| anyhow::anyhow!("Chat tool_call 缺少 function"))?;
        let name = function
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Chat tool_call.function 缺少 name"))?;
        let arguments = json_value_as_chat_string(function.get("arguments"))
            .unwrap_or_else(|| "{}".to_string());
        let call_id = object
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("call_codey_{}", Uuid::new_v4()));
        let tool_name = tool_bridge.restore_upstream_name(name)?;
        output.push(responses_tool_call_item_from_upstream_arguments(
            &tool_name,
            call_id,
            arguments,
            "completed",
            "Chat custom tool_call.function.arguments",
        )?);
    }
    Ok(())
}

pub(crate) fn append_legacy_chat_function_call_to_responses_output(
    function_call: &Value,
    output: &mut Vec<Value>,
    tool_bridge: &ResponsesToolBridge,
) -> Result<()> {
    if function_call.is_null() {
        return Ok(());
    }
    let function = function_call
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("Chat message.function_call 必须是对象"))?;
    let name = function
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Chat message.function_call 缺少 name"))?;
    let tool_name = tool_bridge.restore_upstream_name(name)?;
    output.push(responses_tool_call_item_from_upstream_arguments(
        &tool_name,
        format!("call_codey_{}", Uuid::new_v4()),
        json_value_as_chat_string(function.get("arguments")).unwrap_or_else(|| "{}".to_string()),
        "completed",
        "Chat legacy custom function_call.arguments",
    )?);
    Ok(())
}

fn chat_usage_has_token_counts(usage: &Value) -> bool {
    let Some(object) = usage.as_object() else {
        return false;
    };
    [
        "prompt_tokens",
        "input_tokens",
        "completion_tokens",
        "output_tokens",
        "total_tokens",
        "cache_creation_input_tokens",
        "cache_creation_tokens",
        "cache_write_input_tokens",
    ]
    .iter()
    .any(|field| object.get(*field).and_then(Value::as_u64).is_some())
        || [
            "/prompt_tokens_details/cached_tokens",
            "/input_tokens_details/cached_tokens",
            "/completion_tokens_details/reasoning_tokens",
            "/output_tokens_details/reasoning_tokens",
            "/input_tokens_details/cache_write_tokens",
            "/prompt_tokens_details/cache_write_tokens",
        ]
        .iter()
        .any(|path| usage.pointer(path).and_then(Value::as_u64).is_some())
}

pub(crate) fn chat_usage_to_responses_usage(usage: &Value) -> Option<Value> {
    if !chat_usage_has_token_counts(usage) {
        return None;
    }
    let input_tokens = usage
        .get("prompt_tokens")
        .or_else(|| usage.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = usage
        .get("completion_tokens")
        .or_else(|| usage.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total_tokens = usage
        .get("total_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(input_tokens.saturating_add(output_tokens));
    let cached_tokens = usage
        .get("prompt_tokens_details")
        .or_else(|| usage.get("input_tokens_details"))
        .and_then(|details| details.get("cached_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let reasoning_tokens = usage
        .get("completion_tokens_details")
        .or_else(|| usage.get("output_tokens_details"))
        .and_then(|details| details.get("reasoning_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let mut input_details = json!({"cached_tokens": cached_tokens});
    if let Some(writes) = [
        "/input_tokens_details/cache_write_tokens",
        "/prompt_tokens_details/cache_write_tokens",
        "/cache_creation_input_tokens",
        "/cache_creation_tokens",
        "/cache_write_input_tokens",
    ]
    .iter()
    .find_map(|path| usage.pointer(path).and_then(Value::as_u64))
    {
        input_details["cache_write_tokens"] = json!(writes);
    }
    Some(json!({
        "input_tokens": input_tokens,
        "input_tokens_details": input_details,
        "output_tokens": output_tokens,
        "output_tokens_details": {"reasoning_tokens": reasoning_tokens},
        "total_tokens": total_tokens,
    }))
}

#[derive(Debug, Default)]
pub(crate) struct ChatSseToolCall {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) arguments: String,
}

#[derive(Debug)]
pub(crate) struct ChatSseAccumulator {
    retain_text: bool,
    pub(crate) id: String,
    pub(crate) created: i64,
    pub(crate) model: String,
    pub(crate) content: String,
    pub(crate) reasoning_content: Option<String>,
    pub(crate) refusal: String,
    pub(crate) annotations: Vec<Value>,
    pub(crate) saw_output: bool,
    pub(crate) tool_calls: BTreeMap<usize, ChatSseToolCall>,
    pub(crate) finish_reason: Option<String>,
    pub(crate) usage: Option<Value>,
    /// Set once the upstream emitted the `[DONE]` sentinel.
    pub(crate) done: bool,
}

impl ChatSseAccumulator {
    pub(crate) fn new(model: &str) -> Self {
        Self {
            retain_text: true,
            id: format!("chatcmpl_codey_{}", Uuid::new_v4()),
            created: current_unix_timestamp(),
            model: model.to_string(),
            content: String::new(),
            reasoning_content: None,
            refusal: String::new(),
            annotations: Vec::new(),
            saw_output: false,
            tool_calls: BTreeMap::new(),
            finish_reason: None,
            usage: None,
            done: false,
        }
    }

    pub(crate) fn for_streaming(model: &str) -> Self {
        Self {
            retain_text: false,
            ..Self::new(model)
        }
    }

    pub(crate) fn ingest(&mut self, chunk: &Value) -> Result<()> {
        check_upstream_stream_failure(chunk)?;
        if let Some(id) = chunk
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            self.id = id.to_string();
        }
        if let Some(created) = chunk.get("created").and_then(Value::as_i64) {
            self.created = created;
        }
        if let Some(model) = chunk
            .get("model")
            .and_then(Value::as_str)
            .filter(|model| !model.is_empty())
        {
            self.model = model.to_string();
        }
        if let Some(usage) = chunk
            .get("usage")
            .filter(|usage| chat_usage_has_token_counts(usage))
        {
            self.usage = Some(usage.clone());
        }
        let Some(choices) = chunk.get("choices").and_then(Value::as_array) else {
            return Ok(());
        };
        for choice in choices {
            if chat_stream_index(choice.get("index"), "choices[].index")? != 0 {
                continue;
            }
            if let Some(finish_reason) = choice.get("finish_reason").and_then(Value::as_str) {
                self.finish_reason = Some(finish_reason.to_string());
            }
            let Some(delta) = choice
                .get("delta")
                .or_else(|| choice.get("message"))
                .and_then(Value::as_object)
            else {
                continue;
            };
            // ResponsesSseState already retains text for the final streaming events,
            // while saw_output tracks whether any real output arrived across both modes.
            if let Some(reasoning) = delta.get("reasoning_content").and_then(Value::as_str) {
                self.saw_output |= !reasoning.is_empty();
                if self.retain_text {
                    self.reasoning_content
                        .get_or_insert_default()
                        .push_str(reasoning);
                }
            }
            if let Some(content) = delta.get("content") {
                match content {
                    Value::String(text) => {
                        self.saw_output |= !text.is_empty();
                        if self.retain_text {
                            self.content.push_str(text);
                        }
                    }
                    other => {
                        let text = chat_message_content_text(other);
                        self.saw_output |= !text.is_empty();
                        if self.retain_text {
                            self.content.push_str(&text);
                        }
                    }
                }
            }
            if let Some(refusal) = delta.get("refusal").and_then(Value::as_str) {
                self.saw_output |= !refusal.is_empty();
                if self.retain_text {
                    self.refusal.push_str(refusal);
                }
            }
            if self.retain_text
                && let Some(annotations) = delta.get("annotations").and_then(Value::as_array)
            {
                self.annotations
                    .extend(annotations.iter().filter_map(normalize_chat_annotation));
            }
            if let Some(tool_calls) = delta
                .get("tool_calls")
                .filter(|tool_calls| !tool_calls.is_null())
            {
                self.ingest_tool_calls(tool_calls)?;
            }
            if let Some(function_call) = delta
                .get("function_call")
                .filter(|function_call| !function_call.is_null())
            {
                self.ingest_legacy_function_call(function_call)?;
            }
        }
        Ok(())
    }

    fn ingest_tool_calls(&mut self, tool_calls: &Value) -> Result<()> {
        for call in chat_stream_tool_calls(tool_calls)? {
            let delta = ChatToolDelta::indexed(call)?;
            let tool = self.tool_calls.entry(delta.index).or_default();
            if let Some(id) = delta.id {
                delta.check_id(&tool.id)?;
                if tool.id.is_empty() {
                    tool.id = id.to_owned();
                }
            }
            tool.name.push_str(delta.name.unwrap_or_default());
            tool.arguments
                .push_str(delta.arguments.as_deref().unwrap_or_default());
        }
        Ok(())
    }

    fn ingest_legacy_function_call(&mut self, call: &Value) -> Result<()> {
        let index = chat_legacy_tool_slot(self.tool_calls.get(&0).map(|tool| tool.name.as_str()));
        let delta = ChatToolDelta::function(index, None, call, "function_call")?;
        let tool = self.tool_calls.entry(index).or_default();
        tool.name.push_str(delta.name.unwrap_or_default());
        tool.arguments
            .push_str(delta.arguments.as_deref().unwrap_or_default());
        Ok(())
    }

    fn prepare_finish(&mut self, done: bool) -> Result<bool> {
        let has_finish_reason = self
            .finish_reason
            .as_deref()
            .is_some_and(|reason| !reason.trim().is_empty());
        if !done && !has_finish_reason {
            anyhow::bail!("Chat Completions SSE 在 [DONE] 或 finish_reason 前断开");
        }
        self.tool_calls.retain(|_, tool| {
            !(tool.name.is_empty() && tool.arguments.is_empty() && tool.id.is_empty())
        });
        if !has_finish_reason && !self.saw_output && self.tool_calls.is_empty() {
            anyhow::bail!("Chat Completions SSE 未返回 finish_reason 或任何有效输出即结束");
        }
        if let Some((target, source)) =
            chat_tool_merge_pair(&self.tool_calls, |tool| tool.name.is_empty())
            && let Some(merged) = self.tool_calls.remove(&source)
        {
            let tool = self
                .tool_calls
                .get_mut(&target)
                .expect("named tool call exists");
            if tool.id.is_empty() {
                tool.id = merged.id;
            }
            if tool.arguments.is_empty() {
                tool.arguments = merged.arguments;
            } else {
                tool.arguments.push_str(&merged.arguments);
            }
        }
        if self.tool_calls.values().any(|tool| tool.name.is_empty()) {
            anyhow::bail!("Chat stream tool_call 缺少 function.name");
        }
        Ok(has_finish_reason)
    }

    pub(crate) fn finish_streaming(
        mut self,
        done: bool,
        tool_bridge: &ResponsesToolBridge,
    ) -> Result<(String, Option<Value>, Option<&'static str>)> {
        let has_finish_reason = self.prepare_finish(done)?;
        // 仅在诊断中显示已知原因，供应商自定义值仍按原协议处理。
        let finish_reason = self
            .finish_reason
            .as_deref()
            .filter(|reason| {
                matches!(
                    *reason,
                    "stop" | "length" | "content_filter" | "tool_calls" | "function_call"
                )
            })
            .unwrap_or("unknown");
        for tool_call in self.tool_calls.values() {
            let tool_name = tool_bridge
                .restore_upstream_name(&tool_call.name)
                .with_context(|| {
                    format!("转换 Chat Completions 流式结果失败（finish_reason={finish_reason}）")
                })?;
            if tool_name.is_custom() {
                custom_tool_input_from_arguments(
                    &tool_call.arguments,
                    "Chat custom tool_call.function.arguments",
                )
                .with_context(|| {
                    format!("转换 Chat Completions 流式结果失败（finish_reason={finish_reason}）")
                })?;
            } else if (!has_finish_reason || self.finish_reason.as_deref() == Some("length"))
                && !tool_call.arguments.trim().is_empty()
                && serde_json::from_str::<serde::de::IgnoredAny>(&tool_call.arguments).is_err()
            {
                anyhow::bail!(
                    "Chat Completions 流式工具参数被截断或未闭合（finish_reason={finish_reason}）"
                );
            }
        }
        let incomplete_reason = match self.finish_reason.as_deref() {
            Some("length") => Some("max_output_tokens"),
            Some("content_filter") => Some("content_filter"),
            _ => None,
        };
        let usage = self.usage.as_ref().and_then(chat_usage_to_responses_usage);
        Ok((self.model, usage, incomplete_reason))
    }

    pub(crate) fn into_chat_completion(mut self, done: bool) -> Result<Value> {
        self.prepare_finish(done)?;
        let mut message = serde_json::Map::from_iter([(
            "role".to_string(),
            Value::String("assistant".to_string()),
        )]);
        if !self.content.is_empty() {
            message.insert("content".to_string(), Value::String(self.content));
        } else {
            message.insert("content".to_string(), Value::Null);
        }
        if !self.refusal.is_empty() {
            message.insert("refusal".to_string(), Value::String(self.refusal));
        }
        if let Some(reasoning) = self.reasoning_content {
            message.insert("reasoning_content".to_string(), Value::String(reasoning));
        }
        if !self.annotations.is_empty() {
            message.insert("annotations".to_string(), Value::Array(self.annotations));
        }
        if !self.tool_calls.is_empty() {
            let mut calls = Vec::with_capacity(self.tool_calls.len());
            for tool_call in self.tool_calls.into_values() {
                calls.push(json!({
                    "id": if tool_call.id.is_empty() {
                        format!("call_codey_{}", Uuid::new_v4())
                    } else {
                        tool_call.id
                    },
                    "type": "function",
                    "function": {
                        "name": tool_call.name,
                        "arguments": tool_call.arguments,
                    }
                }));
            }
            message.insert("tool_calls".to_string(), Value::Array(calls));
        }
        let mut chat = json!({
            "id": self.id,
            "object": "chat.completion",
            "created": self.created,
            "model": self.model,
            "choices": [{
                "index": 0,
                "message": Value::Object(message),
                "finish_reason": self.finish_reason,
            }],
        });
        if let Some(usage) = self.usage {
            chat.as_object_mut()
                .expect("Chat completion wrapper must be an object")
                .insert("usage".to_string(), usage);
        }
        Ok(chat)
    }
}

pub(crate) async fn collect_chat_completion_sse(
    prepared: &mut PreparedUpstreamResponse,
    model: &str,
    probe: Option<&RouteRequestLogProbe>,
) -> Result<Value> {
    let mut accumulator = ChatSseAccumulator::new(model);
    collect_sse_frames(prepared, &mut accumulator, probe).await?;
    let done = accumulator.done;
    accumulator.into_chat_completion(done)
}

pub(crate) async fn stream_chat_completions_as_responses<D>(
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
    let mut accumulator = ChatSseAccumulator::for_streaming(model);
    let request_log_probe = downstream.request_log_probe().cloned();
    let result: Result<()> = async {
        let mut frames = SseFrameBuffer::new(
            ChatSseAccumulator::PROTOCOL_LABEL,
            ChatSseAccumulator::MAX_BUFFER_BYTES,
        );
        let mut done = false;
        while let Some(chunk) = await_upstream(
            downstream,
            read_prepared_upstream_chunk(
                &mut prepared,
                ChatSseAccumulator::READ_OPERATION,
                request_log_probe.as_ref(),
            ),
        )
        .await??
        {
            let mut input = chunk.as_ref();
            while let Some(frame) = frames.next_frame(&mut input)? {
                let Some(data) = sse_frame_data(frame)? else {
                    continue;
                };
                if data.trim() == "[DONE]" {
                    done = true;
                    break;
                }
                let event = sse_json_frame(&data, ChatSseAccumulator::PROTOCOL_LABEL, false)?;
                emit_chat_stream_event(&mut accumulator, &mut output, downstream, &event).await?;
            }
            if done {
                break;
            }
        }
        if !done && let Some(data) = frames.tail_data()? {
            done = data.trim() == "[DONE]";
            if !done {
                let event = sse_json_frame(&data, ChatSseAccumulator::PROTOCOL_LABEL, true)?;
                emit_chat_stream_event(&mut accumulator, &mut output, downstream, &event).await?;
            }
        }
        let (upstream_model, usage, incomplete_reason) =
            accumulator.finish_streaming(done, tool_bridge)?;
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

fn chat_stream_index(value: Option<&Value>, field: &str) -> Result<u64> {
    match value {
        None | Some(Value::Null) => Ok(0),
        Some(value) => value
            .as_u64()
            .ok_or_else(|| anyhow::anyhow!("Chat SSE {field} 必须是非负整数，单项可省略")),
    }
}

fn chat_stream_tool_calls(value: &Value) -> Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .context("Chat stream delta.tool_calls 必须是数组")
}

struct ChatToolDelta<'a> {
    index: usize,
    id: Option<&'a str>,
    name: Option<&'a str>,
    arguments: Option<Cow<'a, str>>,
}

impl<'a> ChatToolDelta<'a> {
    fn indexed(call: &'a Value) -> Result<Self> {
        let object = call
            .as_object()
            .context("Chat stream tool_call delta 必须是对象")?;
        let index = chat_stream_index(object.get("index"), "tool_calls[].index")?;
        let index = usize::try_from(index)
            .ok()
            .filter(|&i| i != CHAT_STREAM_LEGACY_TOOL_SLOT)
            .context("Chat SSE tool_calls[].index 超出范围，请从 0 开始编号")?;
        let id = match object.get("id") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) => (!id.is_empty()).then_some(id.as_str()),
            _ => anyhow::bail!("Chat SSE tool_calls[].id 必须是字符串（index={index}）"),
        };
        match object.get("type") {
            None | Some(Value::Null) => (),
            Some(Value::String(kind)) if kind.trim().is_empty() || kind == "function" => (),
            _ => anyhow::bail!(
                "Chat SSE tool_calls[].type 不受支持，请使用 function（index={index}）"
            ),
        }
        Self::function(index, id, &call["function"], "tool_calls[].function")
    }

    fn function(
        index: usize,
        id: Option<&'a str>,
        function: &'a Value,
        field: &str,
    ) -> Result<Self> {
        if !function.is_null() && !function.is_object() {
            anyhow::bail!("Chat SSE {field} 必须是对象");
        }
        let name = match function.get("name") {
            None | Some(Value::Null) => None,
            Some(Value::String(name)) => Some(name.as_str()),
            _ => anyhow::bail!("Chat SSE {field}.name 必须是字符串"),
        };
        let arguments = match function.get("arguments") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => Some(Cow::Borrowed(text.as_str())),
            Some(other) => Some(Cow::Owned(serde_json::to_string(other)?)),
        };
        Ok(Self {
            index,
            id,
            name,
            arguments,
        })
    }

    fn check_id(&self, previous: &str) -> Result<()> {
        if !previous.is_empty() && self.id.is_some_and(|id| id != previous) {
            anyhow::bail!(
                "Chat SSE tool_calls[].id 冲突（index={}），请为不同调用分配独立索引",
                self.index
            );
        }
        Ok(())
    }
}

/// legacy `function_call` 增量没有索引语义，一次响应里最多只有一个函数调用，默认使用
/// 独立槽位；只有 0 号索引槽位已经建立、还在等名字时才并入它，见 [`chat_legacy_tool_slot`]。
const CHAT_STREAM_LEGACY_TOOL_SLOT: usize = usize::MAX;

/// 上游有时把同一次调用拆成两种形状：索引式增量先给出调用 ID 和参数，legacy 增量再补
/// 名字。此时 0 号槽位正等着名字，legacy 增量并入它，调用 ID 和名字才能落在同一次调用上。
/// 其余情况 legacy 增量使用独立槽位：0 号槽位已经带有别的名字，或者还没有索引式槽位，
/// 强行并入会把两个真实的调用拼成一个，静默丢掉其中一个工具。
pub(crate) fn chat_legacy_tool_slot(indexed_name: Option<&str>) -> usize {
    match indexed_name {
        Some("") => 0,
        _ => CHAT_STREAM_LEGACY_TOOL_SLOT,
    }
}

/// 判断两种形状是否指向同一次工具调用：恰好一个 legacy 槽位与一个索引式槽位，且其中
/// 只有一个已经拿到名字时，返回 `(保留槽位, 并入槽位)`。缺名字的槽位还没有向下游发出
/// 任何事件，并入不会与已下发的事件冲突；其他组合保持原样，由收尾逻辑决定是否报错。
pub(crate) fn chat_tool_merge_pair<T>(
    tools: &BTreeMap<usize, T>,
    name_is_empty: impl Fn(&T) -> bool,
) -> Option<(usize, usize)> {
    if tools.len() != 2 {
        return None;
    }
    let legacy = tools.get(&CHAT_STREAM_LEGACY_TOOL_SLOT)?;
    let (&index, indexed) = tools.first_key_value()?;
    match (name_is_empty(legacy), name_is_empty(indexed)) {
        (false, true) => Some((CHAT_STREAM_LEGACY_TOOL_SLOT, index)),
        (true, false) => Some((index, CHAT_STREAM_LEGACY_TOOL_SLOT)),
        _ => None,
    }
}

pub(crate) async fn emit_chat_stream_event<D>(
    accumulator: &mut ChatSseAccumulator,
    output: &mut ResponsesSseState<'_>,
    downstream: &mut D,
    event: &Value,
) -> Result<()>
where
    D: ResponsesDownstream + ?Sized,
{
    // 先验证整条事件。上游调用 ID 只在累积器中核对，下游已发出的 ID 可以是临时值。
    accumulator.ingest(event)?;
    let Some(choices) = event.get("choices").and_then(Value::as_array) else {
        return Ok(());
    };
    for choice in choices {
        if chat_stream_index(choice.get("index"), "choices[].index")? != 0 {
            continue;
        }
        let Some(delta) = choice
            .get("delta")
            .or_else(|| choice.get("message"))
            .and_then(Value::as_object)
        else {
            continue;
        };
        if let Some(reasoning) = delta.get("reasoning_content").and_then(Value::as_str) {
            let events = output.reasoning_delta(reasoning)?;
            output.write_events(downstream, events).await?;
        }
        if let Some(content) = delta.get("content") {
            match content {
                Value::String(text) => {
                    output
                        .emit_message_delta(downstream, StreamMessagePart::Text, text)
                        .await?
                }
                other => {
                    let text = chat_message_content_text(other);
                    output
                        .emit_message_delta(downstream, StreamMessagePart::Text, &text)
                        .await?;
                }
            }
        }
        if let Some(refusal) = delta.get("refusal").and_then(Value::as_str) {
            output
                .emit_message_delta(downstream, StreamMessagePart::Refusal, refusal)
                .await?;
        }
        if let Some(annotations) = delta.get("annotations").and_then(Value::as_array) {
            let normalized = annotations
                .iter()
                .filter_map(normalize_chat_annotation)
                .collect::<Vec<_>>();
            if !normalized.is_empty() {
                let added = output.ensure_message()?;
                output.write_events(downstream, added).await?;
                if let Some(message) = output.active_message_mut() {
                    message.annotations.extend(normalized);
                }
            }
        }
        if let Some(tool_calls) = delta
            .get("tool_calls")
            .filter(|tool_calls| !tool_calls.is_null())
        {
            for call in chat_stream_tool_calls(tool_calls)? {
                let tool = ChatToolDelta::indexed(call)?;
                output
                    .emit_tool_delta(
                        downstream,
                        tool.index,
                        tool.id,
                        tool.name,
                        tool.arguments.as_deref(),
                        None,
                        false,
                    )
                    .await?;
            }
        }
        if let Some(call) = delta.get("function_call").filter(|call| !call.is_null()) {
            let index = chat_legacy_tool_slot(output.tools.get(&0).map(|tool| tool.name.as_str()));
            let tool = ChatToolDelta::function(index, None, call, "function_call")?;
            output
                .emit_tool_delta(
                    downstream,
                    index,
                    None,
                    tool.name,
                    tool.arguments.as_deref(),
                    None,
                    false,
                )
                .await?;
        }
    }
    Ok(())
}

pub(crate) fn parse_chat_completion_sse_bytes(bytes: &[u8], model: &str) -> Result<Value> {
    let mut accumulator = ChatSseAccumulator::new(model);
    parse_sse_frames(bytes, &mut accumulator)?;
    let done = accumulator.done;
    accumulator.into_chat_completion(done)
}
