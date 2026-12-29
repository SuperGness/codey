use super::*;

/// Relays a successful Chat Completions or Anthropic Messages response as
/// Responses output. Both adapted protocols share one shape: sniff the body,
/// stream SSE when the client asked for a stream, otherwise collect the full
/// message and emit it as JSON or as a replayed event list.
pub(crate) async fn write_adapted_upstream_as_responses<D>(
    downstream: &mut D,
    response: reqwest::Response,
    bridge: ProtocolBridge,
    model: &str,
    stream_requested: bool,
    route: &RouteTarget,
    tool_bridge: &ResponsesToolBridge,
) -> Result<()>
where
    D: ResponsesDownstream + ?Sized,
{
    debug_assert!(response.status().is_success());
    let anthropic = bridge == ProtocolBridge::ResponsesToAnthropicMessages;
    let (protocol_label, read_operation) = if anthropic {
        ("Anthropic Messages", "读取 Anthropic Messages 上游响应失败")
    } else {
        ("Chat Completions", "读取 Chat Completions 上游响应失败")
    };
    let probe = downstream.request_log_probe().cloned();
    let conversion_error = |error: anyhow::Error| {
        let detail = stream_error_detail(&error, route);
        if let Some(probe) = &probe {
            probe.mark_upstream_error_summary(&detail);
        }
        format!(
            "线路「{}」的 {protocol_label} 响应无法转换为 Responses，{detail}",
            route_display_name(route),
        )
    };
    let mut prepared = match await_upstream(
        downstream,
        prepare_upstream_response(response, read_operation, probe.as_ref()),
    )
    .await?
    {
        Ok(prepared) => prepared,
        Err(error) => {
            return downstream
                .write_error(
                    502,
                    if error.is::<ContextLengthExceeded>() {
                        CONTEXT_LENGTH_EXCEEDED
                    } else {
                        "upstream_protocol_error"
                    },
                    conversion_error(error),
                    Some(route),
                )
                .await;
        }
    };
    if stream_requested && prepared.is_sse {
        return stream_adapted_as_responses(
            downstream,
            prepared,
            bridge,
            model,
            route,
            tool_bridge,
        )
        .await;
    }
    let collected = await_upstream(
        downstream,
        read_adapted_message(&mut prepared, bridge, model, probe.as_ref()),
    )
    .await?
    .and_then(|raw| {
        convert_adapted_message(raw, bridge, model, route, tool_bridge, probe.as_ref())
    });
    let mut responses = match collected {
        Ok(responses) => responses,
        Err(error) => {
            return downstream
                .write_error(
                    502,
                    if error.is::<ContextLengthExceeded>() {
                        CONTEXT_LENGTH_EXCEEDED
                    } else {
                        "upstream_protocol_error"
                    },
                    conversion_error(error),
                    Some(route),
                )
                .await;
        }
    };
    if let Some(history) = downstream.adapted_history() {
        // Chat 的上游 ID 无法用于本地续接。WebSocket 回放与实时转换使用同一类本地 ID。
        if !anthropic {
            responses["id"] = Value::String(format!("resp_codey_{}", Uuid::new_v4()));
        }
        let output = responses["output"]
            .as_array()
            .expect("adapted response has output");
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
    if stream_requested {
        write_responses_response_as_events(downstream, &responses).await?;
    } else {
        downstream.write_json(200, &responses).await?;
    }
    if let Some(history) = downstream.adapted_history() {
        history.commit_response(
            responses["id"]
                .as_str()
                .expect("adapted response has an id"),
        );
    }
    Ok(())
}

/// Reads a bounded error body inside one fixed deadline. Success bodies use the
/// same total budget, so an error stream that dribbles a few bytes before every
/// idle timeout must not hold the connection, the request log and any session
/// compaction lock past the limit the success path already has.
pub(crate) async fn read_bounded_upstream_error_body(
    response: reqwest::Response,
    probe: Option<&RouteRequestLogProbe>,
    deadline: tokio::time::Instant,
) -> Result<Vec<u8>> {
    let mut response = response;
    let read_body = async {
        let mut body = Vec::new();
        while let Some(chunk) =
            read_upstream_chunk(&mut response, "读取上游错误响应失败", probe).await?
        {
            let remaining = MAX_UPSTREAM_ERROR_BYTES.saturating_sub(body.len());
            if remaining == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
            if body.len() == MAX_UPSTREAM_ERROR_BYTES {
                break;
            }
        }
        Ok(body)
    };
    tokio::time::timeout_at(deadline, read_body)
        .await
        .map_err(|_| anyhow::Error::new(UpstreamResponseDeadline))?
}

/// 非流式下游与摘要请求共用上游解码。少数中继把 SSE 标成普通 JSON。
pub(crate) async fn read_adapted_message(
    prepared: &mut PreparedUpstreamResponse,
    bridge: ProtocolBridge,
    model: &str,
    probe: Option<&RouteRequestLogProbe>,
) -> Result<Value> {
    let anthropic = bridge == ProtocolBridge::ResponsesToAnthropicMessages;
    if prepared.is_sse {
        return if anthropic {
            collect_anthropic_message_sse(prepared, model, probe).await
        } else {
            collect_chat_completion_sse(prepared, model, probe).await
        };
    }
    let bytes = read_bounded_prepared_upstream_body(
        prepared,
        MAX_UPSTREAM_RESPONSE_BYTES,
        "读取上游响应失败",
        probe,
    )
    .await?;
    match serde_json::from_slice(&bytes) {
        Ok(value) => Ok(value),
        Err(error)
            if bytes
                .split(|b| matches!(b, b'\r' | b'\n'))
                .any(|line| line.starts_with(b"data:") || line.starts_with(b"event:")) =>
        {
            if anthropic {
                parse_anthropic_message_sse_bytes(&bytes, model)
            } else {
                parse_chat_completion_sse_bytes(&bytes, model)
            }
            .with_context(|| format!("{} 响应解析失败，JSON 错误为 {error}", bridge.label()))
        }
        Err(error) => {
            Err(error).with_context(|| format!("{} 上游响应不是有效 JSON", bridge.label()))
        }
    }
}

pub(crate) fn convert_adapted_message(
    raw: Value,
    bridge: ProtocolBridge,
    model: &str,
    route: &RouteTarget,
    tool_bridge: &ResponsesToolBridge,
    probe: Option<&RouteRequestLogProbe>,
) -> Result<Value> {
    observe_upstream_response_model(probe, &raw);
    let supplied = has_usage(&raw["usage"]);
    let response = match bridge {
        ProtocolBridge::ResponsesToChatCompletions => {
            chat_completion_to_responses_body_with_tool_bridge(raw, model, tool_bridge)?
        }
        ProtocolBridge::ResponsesToAnthropicMessages => {
            anthropic_message_to_route_responses_body(&raw, model, tool_bridge, route)?
        }
        ProtocolBridge::NativeResponses => unreachable!("原生响应无需协议转换"),
    };
    if supplied
        && response.get("usage").is_none()
        && let Some(probe) = probe
    {
        probe.mark_usage_unavailable("invalid_token_usage");
    }
    Ok(response)
}

fn has_usage(value: &Value) -> bool {
    !value.is_null() && !value.as_object().is_some_and(|obj| obj.is_empty())
}

enum AdaptedStream {
    Chat(ChatSseAccumulator),
    Anthropic(AnthropicSseAccumulator),
}

/// 两种协议共用分帧、断流处理、结束事件和日志提交，各自处理增量事件。
pub(crate) async fn stream_adapted_as_responses<D: ResponsesDownstream + ?Sized>(
    downstream: &mut D,
    mut prepared: PreparedUpstreamResponse,
    bridge: ProtocolBridge,
    model: &str,
    route: &RouteTarget,
    tool_bridge: &ResponsesToolBridge,
) -> Result<()> {
    use AdaptedStream::*;
    let (mut source, protocol, operation) = match bridge {
        ProtocolBridge::ResponsesToChatCompletions => (
            Chat(ChatSseAccumulator::for_streaming(model)),
            ChatSseAccumulator::PROTOCOL_LABEL,
            ChatSseAccumulator::READ_OPERATION,
        ),
        ProtocolBridge::ResponsesToAnthropicMessages => (
            Anthropic(AnthropicSseAccumulator::for_streaming(model)),
            AnthropicSseAccumulator::PROTOCOL_LABEL,
            AnthropicSseAccumulator::READ_OPERATION,
        ),
        ProtocolBridge::NativeResponses => unreachable!("原生响应无需协议转换"),
    };
    let mut output = ResponsesSseState::new(model, tool_bridge);
    let retry_advice = prepared.retry_advice.take();
    prepared.retained.get_or_insert_with(Default::default);
    output.start(downstream).await?;
    let probe = downstream.request_log_probe().cloned();
    let result: Result<()> = async {
        let mut frames = SseFrameBuffer::new(protocol, MAX_UPSTREAM_SSE_BUFFER_BYTES);
        'reading: loop {
            let chunk = await_upstream(
                downstream,
                read_prepared_upstream_chunk(&mut prepared, operation, probe.as_ref()),
            )
            .await??;
            let mut input = chunk.as_deref().unwrap_or_default();
            let trailing = chunk.is_none();
            loop {
                let data = if trailing {
                    frames.tail_data()?
                } else {
                    let Some(frame) = frames.next_frame(&mut input)? else {
                        break;
                    };
                    sse_frame_data(frame)?
                };
                if let Some(data) = data {
                    match &mut source {
                        Chat(acc) => {
                            if data.trim() == "[DONE]" {
                                acc.done = true;
                                break 'reading;
                            }
                            let event = sse_json_frame(&data, protocol, trailing)?;
                            emit_chat_stream_event(acc, &mut output, downstream, &event).await?;
                        }
                        Anthropic(acc) => {
                            let event = sse_json_frame(&data, protocol, trailing)?;
                            acc.ingest(&event)?;
                            emit_anthropic_stream_event(&mut output, downstream, &event).await?;
                            if acc.stopped {
                                break 'reading;
                            }
                        }
                    }
                }
                if trailing {
                    break 'reading;
                }
            }
        }
        let supplied = match &source {
            Chat(acc) => acc.usage.supplied(),
            Anthropic(acc) => acc.usage.supplied(),
        };
        let (upstream_model, usage, incomplete_reason) = match source {
            Chat(acc) => {
                let done = acc.done;
                acc.finish_streaming(done, tool_bridge)?
            }
            Anthropic(acc) => acc.finish_streaming(route, tool_bridge)?,
        };
        if let Some(probe) = &probe {
            if !upstream_model.is_empty() {
                probe.observe_upstream_response_model(&upstream_model);
            }
            if supplied && usage.is_none() {
                probe.mark_usage_unavailable("invalid_token_usage");
            }
        }
        if output.output_order.is_empty() && output.tools.is_empty() {
            let events = output.ensure_message()?;
            output.write_events(downstream, events).await?;
        }
        output.finish(downstream, usage, incomplete_reason).await
    }
    .await;
    if let Err(error) = &result
        && !error.is::<DownstreamClosed>()
    {
        observe_upstream_stream_error(probe.as_ref(), error, route);
        let failure = streaming_response_failure(error, route, retry_advice);
        // 已有上游错误时，发送失败事件本身也可能遇到下游断开，保留最初的错误。
        let _ = output
            .fail_with_error(
                downstream,
                failure.normalized_event_with_status_codes(downstream.stream_retry_status_codes())
                    ["response"]["error"]
                    .clone(),
            )
            .await;
    }
    result
}
