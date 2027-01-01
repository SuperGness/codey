use super::*;
use crate::codex_config::CHATGPT_CODEX_BASE_URL;
use crate::config::ProviderProfile;

#[test]
fn request_log_catalog_exposes_login_status_independently_of_profiles() {
    let mut official = ProviderProfile::new("OpenAI 官方直登");
    official.source_provider_id = Some("openai".into());
    official.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    official.normalize();
    let mut config = CodeyConfig {
        profiles: vec![official, ProviderProfile::new("Third party")],
        ..CodeyConfig::default()
    };
    let response = serde_json::to_value(RequestLogCatalog::from_config(&config)).unwrap();
    assert_eq!(response["officialAccountAvailable"], false);
    assert_eq!(response["profiles"][0]["sourceProviderId"], "openai");
    assert!(response["profiles"][0].get("apiKey").is_none());
    config.official_account_available_this_launch = true;
    config.profiles.clear();
    let response = serde_json::to_value(RequestLogCatalog::from_config(&config)).unwrap();
    assert_eq!(response["officialAccountAvailable"], true);
}

#[test]
fn request_log_catalog_preserves_route_display_fields_without_credentials() {
    let mut third_party = ProviderProfile::new("自建");
    third_party.short_name = "私".into();
    third_party.api_key = "private-test-key".into();
    let mut unnamed = ProviderProfile::new("");
    unnamed.short_name = "中转".into();
    let mut official = ProviderProfile::new("官方线路");
    official.short_name = "官甲".into();
    official.official_account = true;
    official.official_account_id = Some("account-a".into());
    let config = CodeyConfig {
        profiles: vec![third_party, unnamed, official],
        ..CodeyConfig::default()
    };
    let response = serde_json::to_value(RequestLogCatalog::from_config(&config)).unwrap();
    assert_eq!(response["profiles"][0]["shortName"], "私");
    assert_eq!(response["profiles"][1]["shortName"], "中转");
    assert_eq!(response["profiles"][1]["name"], "");
    assert_eq!(response["profiles"][2]["shortName"], "官甲");
    assert_eq!(response["profiles"][2]["officialAccount"], true);
    assert_eq!(response["profiles"][2]["officialAccountId"], "account-a");
    assert!(response["profiles"][0].get("apiKey").is_none());
}

#[test]
fn image_request_uses_the_model_route_instead_of_a_conversation_binding() {
    let mut chat = ProviderProfile::new("Chat");
    chat.id = "chat".into();
    chat.base_url = "https://chat.example/v1".into();
    chat.api_key = "sk-chat".into();
    chat.normalize();
    let mut images = ProviderProfile::new("Images");
    images.id = "images".into();
    images.base_url = "https://images.example/v1".into();
    images.api_key = "sk-images".into();
    images.normalize();
    let chat_id = chat.provider_id().to_string();
    let images_id = images.provider_id().to_string();
    let mut config = CodeyConfig {
        profiles: vec![chat, images],
        default_model: model_alias(&chat_id, "provider-model"),
        ..CodeyConfig::default()
    };
    config
        .selected_models_by_provider
        .insert(chat_id.clone(), vec!["provider-model".into()]);
    config
        .selected_models_by_provider
        .insert(images_id.clone(), vec!["gpt-image-2".into()]);
    let snapshot = RouterSnapshot::from_config(&config);
    assert_eq!(
        snapshot
            .route_for_image_request("gpt-image-2", None)
            .unwrap()
            .provider_id,
        images_id
    );
    assert_eq!(
        snapshot
            .route_for_image_request("unknown-image", None)
            .unwrap()
            .provider_id,
        chat_id
    );
    assert_eq!(
        snapshot
            .route_for_image_request("gpt-image-2", Some(&chat_id))
            .unwrap()
            .provider_id,
        chat_id
    );
    let hinted_alias = snapshot
        .route_for_image_request_observed(
            &model_alias(&images_id, "gpt-image-2"),
            Some(&chat_id),
            None,
        )
        .unwrap();
    assert_eq!(hinted_alias.provider_id, images_id);
    assert_eq!(hinted_alias.upstream_model, "gpt-image-2");
    config
        .selected_models_by_provider
        .get_mut(&chat_id)
        .unwrap()
        .push("gpt-image-2".into());
    let snapshot = RouterSnapshot::from_config(&config);
    assert!(
        snapshot
            .route_for_image_request("gpt-image-2", None)
            .is_err()
    );
}

#[test]
fn disabled_route_has_no_request_target() {
    let mut route = ProviderProfile::new("Disabled");
    route.id = "disabled".into();
    route.base_url = "https://example.com/v1".into();
    route.enabled = false;
    let mut config = CodeyConfig {
        profiles: vec![route],
        ..CodeyConfig::default()
    };
    config
        .selected_models_by_provider
        .insert("disabled".into(), vec!["model".into()]);
    let snapshot = RouterSnapshot::from_config(&config);
    assert!(snapshot.routes.is_empty());
    assert!(
        snapshot
            .target_for_request("disabled/model", None, None)
            .is_err()
    );
}

#[test]
fn fragmented_sse_preserves_frames_tail_and_scan_progress() {
    for large in [false, true] {
        let first = if large {
            "x".repeat(70 * 1024)
        } else {
            "中文🙂".into()
        };
        let source = format!("data: {first}\r\n\r\ndata: second\n\n: heartbeat\r\n\r\ndata: tail");
        for chunk_size in [1, 2, 3, 4, 7, 127, 4096, 65536] {
            let mut buffer = Vec::new();
            let mut cursor = SseCursor::default();
            let mut frames = Vec::new();
            for chunk in source.as_bytes().chunks(chunk_size) {
                compact_sse_buffer(&mut buffer, &mut cursor);
                buffer.extend_from_slice(chunk);
                while let Some(frame) = take_next_sse_frame(&buffer, &mut cursor) {
                    frames.push(frame.to_vec());
                }
                assert!(cursor.scanned >= buffer.len().saturating_sub(3));
                assert!(cursor.scanned >= cursor.consumed);
            }
            assert_eq!(
                frames,
                vec![
                    format!("data: {first}").into_bytes(),
                    b"data: second".to_vec(),
                    b": heartbeat".to_vec()
                ]
            );
            assert_eq!(&buffer[cursor.consumed..], b"data: tail");
            buffer.extend_from_slice(b"\n\n");
            assert_eq!(
                take_next_sse_frame(&buffer, &mut cursor),
                Some(b"data: tail".as_slice())
            );
            compact_sse_buffer(&mut buffer, &mut cursor);
            assert!(buffer.is_empty());
            assert_eq!(cursor.scanned, 0);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn downstream_backpressure_times_out_and_closed_reader_fails() {
    let (mut writer, reader) = tokio::io::duplex(1);
    let start = tokio::time::Instant::now();
    let error = write_all_with_timeout(&mut writer, b"too large", "test write")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("超过写入期限"));
    assert_eq!(start.elapsed(), DOWNSTREAM_WRITE_TIMEOUT);
    drop(reader);
    let error = write_all_with_timeout(&mut writer, b"x", "closed reader")
        .await
        .unwrap_err();
    assert!(error.downcast_ref::<std::io::Error>().is_some());
    assert_eq!(start.elapsed(), DOWNSTREAM_WRITE_TIMEOUT);
}

#[tokio::test]
async fn upstream_body_idle_timeout_is_bounded() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let (release, wait) = oneshot::channel::<()>();
    let mock = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        read_http_request(&mut socket).await.unwrap();
        socket.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n").await.unwrap();
        let _ = wait.await;
    });
    let mut response = test_http_client_builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{address}/responses"))
        .send()
        .await
        .unwrap();
    tokio::time::pause();
    let start = tokio::time::Instant::now();
    let error = read_upstream_chunk(&mut response, "idle test", None)
        .await
        .unwrap_err();
    assert!(error.downcast_ref::<UpstreamReadIdleTimeout>().is_some());
    // Tokio timers round deadlines up to the next millisecond.
    assert!(start.elapsed() >= UPSTREAM_READ_IDLE_TIMEOUT);
    assert!(start.elapsed() <= UPSTREAM_READ_IDLE_TIMEOUT + Duration::from_millis(2));
    drop(release);
    mock.await.unwrap();
}

#[test]
fn sse_sniffer_handles_fragmented_and_mislabeled_prefixes() {
    assert_eq!(classify_upstream_sse_prefix(b"d"), None);
    assert_eq!(classify_upstream_sse_prefix(b"data"), None);
    assert_eq!(classify_upstream_sse_prefix(b"data: {}\n\n"), Some(true));
    assert_eq!(
        classify_upstream_sse_prefix(b"\xef\xbb\xbf event: message\n"),
        Some(true)
    );
    assert_eq!(classify_upstream_sse_prefix(br#"{"ok":true}"#), Some(false));
}

#[test]
fn downstream_content_timing_ignores_control_events() {
    assert!(!responses_event_has_user_content(
        &json!({"type":"response.created"})
    ));
    assert!(!responses_event_has_user_content(
        &json!({"type":"response.output_text.delta","delta":""})
    ));
    assert!(responses_event_has_user_content(
        &json!({"type":"response.output_text.delta","delta":"hello"})
    ));
}

#[test]
fn request_log_projector_waits_for_a_nonempty_content_delta() {
    let probe = RouteRequestLogProbe::detached_test_probe();
    let mut projector = RequestLogMetadataProjector::default();
    projector
        .observe(
            br#"data: {"type":"response.created"}\n\ndata: {"type":"response.output_text.delta","delta":""}\n\n"#,
            &probe,
            Instant::now(),
        )
        .unwrap();
    assert!(!probe.downstream_content_observed_for_test());

    for chunk in br#"data: {"delta":"hello","type":"response.output_text.delta"}\n\n"#.chunks(7) {
        projector.observe(chunk, &probe, Instant::now()).unwrap();
    }
    assert!(probe.downstream_content_observed_for_test());
}

#[test]
fn custom_tool_bridge_description_is_bounded_without_embedding_the_definition() {
    let tool = json!({
        "type":"custom",
        "name":"apply_patch",
        "description":"d".repeat(MAX_CUSTOM_TOOL_BRIDGE_DESCRIPTION_BYTES * 2),
        "format":{"type":"grammar","syntax":"lark","definition":"start: WORD"},
        "unrelated":"must-not-be-forwarded",
    });
    let description = custom_tool_bridge_description(tool.as_object().unwrap()).unwrap();
    assert!(description.len() <= MAX_CUSTOM_TOOL_BRIDGE_DESCRIPTION_BYTES);
    assert!(description.contains("Codey compatibility bridge"));
    assert!(description.contains("\"syntax\":\"lark\""));
    assert!(!description.contains("must-not-be-forwarded"));
}

#[tokio::test]
async fn large_request_json_is_parsed_off_the_router_worker() {
    let encoded = serde_json::to_vec(&json!({
        "model":"test-model",
        "input":"x".repeat(REQUEST_JSON_OFFLOAD_BYTES),
    }))
    .unwrap();
    let budget = Arc::new(Semaphore::new(REQUEST_BODY_BUDGET_PERMITS));
    let permit = acquire_request_body_budget(&budget, encoded.len()).unwrap();
    let held = permit.as_ref().unwrap().num_permits();
    let (encoded, parsed, permit) = parse_responses_request_body(encoded, permit).await.unwrap();
    assert!(encoded.len() >= REQUEST_JSON_OFFLOAD_BYTES);
    assert_eq!(parsed.unwrap()["model"], "test-model");
    assert_eq!(
        budget.available_permits(),
        REQUEST_BODY_BUDGET_PERMITS - held
    );
    drop((encoded, permit));
    assert_eq!(budget.available_permits(), REQUEST_BODY_BUDGET_PERMITS);
}

#[test]
fn request_log_projector_extracts_usage_after_large_terminal_payload() {
    let probe = RouteRequestLogProbe::detached_test_probe();
    let mut projector = RequestLogMetadataProjector::default();
    let event = format!(
        "data: {{\"type\":\"response.completed\",\"response\":{{\"output\":[{{\"text\":\"{}\"}}],\"usage\":{{\"input_tokens\":11,\"output_tokens\":7,\"total_tokens\":18}}}}}}\n\n",
        "x".repeat(128 * 1024)
    );
    for chunk in event.as_bytes().chunks(997) {
        projector.observe(chunk, &probe, Instant::now()).unwrap();
    }
    let usage = probe.token_usage_for_test();
    assert_eq!(usage.input_tokens, Some(11));
    assert_eq!(usage.output_tokens, Some(7));
    assert_eq!(usage.total_tokens, Some(18));
}

#[test]
fn request_log_projector_skips_large_unknown_usage_values() {
    let probe = RouteRequestLogProbe::detached_test_probe();
    let mut projector = RequestLogMetadataProjector::default();
    let event = format!(
        "{{\"usage\":{{\"padding\":[{{\"nested\":[{}0]}}],\"input_tokens\":11,\"output_tokens\":7,\"input_tokens_details\":{{\"cached_tokens\":3}},\"cache_creation_input_tokens\":2,\"output_tokens_details\":{{\"reasoning_tokens\":4}},\"total_tokens\":18}}}}",
        "0,".repeat(128 * 1024)
    );
    for chunk in event.as_bytes().chunks(997) {
        projector.observe(chunk, &probe, Instant::now()).unwrap();
    }

    let usage = probe.token_usage_for_test();
    assert_eq!(usage.input_tokens, Some(11));
    assert_eq!(usage.output_tokens, Some(7));
    assert_eq!(usage.cached_input_tokens, Some(3));
    assert_eq!(usage.cache_creation_input_tokens, Some(2));
    assert_eq!(usage.reasoning_output_tokens, Some(4));
    assert_eq!(usage.total_tokens, Some(18));
}

#[test]
fn request_log_projector_ignores_large_usage_strings() {
    let probe = RouteRequestLogProbe::detached_test_probe();
    let mut projector = RequestLogMetadataProjector::default();
    let event = format!(
        "{{\"usage\":{{\"padding\":\"{}\",\"input_tokens\":11,\"output_tokens\":7,\"total_tokens\":18}}}}",
        "x".repeat(128 * 1024)
    );
    for chunk in event.as_bytes().chunks(997) {
        projector.observe(chunk, &probe, Instant::now()).unwrap();
    }

    let usage = probe.token_usage_for_test();
    assert_eq!(usage.input_tokens, Some(11));
    assert_eq!(usage.output_tokens, Some(7));
    assert_eq!(usage.total_tokens, Some(18));
}

#[test]
fn request_log_projector_preserves_terminal_status_and_error_metadata() {
    let probe = RouteRequestLogProbe::detached_test_probe();
    let mut projector = RequestLogMetadataProjector::default();
    let event = br#"data: {"type":"response.failed","response":{"status":"failed","output":[],"error":{"code":"quota_exhausted"}}}\n\n"#;
    for chunk in event.chunks(13) {
        projector.observe(chunk, &probe, Instant::now()).unwrap();
    }

    let (status, error_code, unavailable_reason) = probe.projected_metadata_for_test();
    assert_eq!(status.as_deref(), Some("failed"));
    assert_eq!(error_code.as_deref(), Some("quota_exhausted"));
    assert_eq!(unavailable_reason, None);
}

#[test]
fn request_log_response_tap_accepts_one_large_upstream_chunk() {
    let probe = RouteRequestLogProbe::detached_test_probe();
    let mut tap = RequestLogResponseTap::new(probe.clone());
    let chunk = Bytes::from(
        format!(
            "data: {{\"type\":\"response.completed\",\"response\":{{\"output\":[{{\"text\":\"{}\"}}],\"usage\":{{\"input_tokens\":11,\"output_tokens\":7}}}}}}\n\n",
            "x".repeat(3 * 1024 * 1024)
        )
        .into_bytes(),
    );

    tap.observe(&chunk);
    tap.finish();

    assert_eq!(probe.token_usage_for_test().total_tokens, Some(18));
    let (_, _, unavailable_reason) = probe.projected_metadata_for_test();
    assert_eq!(unavailable_reason, None);
}

#[test]
fn request_log_response_tap_never_saturates_and_keeps_terminal_usage() {
    let probe = RouteRequestLogProbe::detached_test_probe();
    let mut tap = RequestLogResponseTap::new(probe.clone());
    let delta = Bytes::from_static(
        b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n",
    );

    for _ in 0..10_000 {
        tap.observe(&delta);
    }
    tap.observe(&Bytes::from_static(
        b"data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":11,\"output_tokens\":7}}}\n\n",
    ));
    tap.finish();

    assert_eq!(probe.token_usage_for_test().total_tokens, Some(18));
    let (_, _, unavailable_reason) = probe.projected_metadata_for_test();
    assert_eq!(unavailable_reason, None);
}

#[test]
fn request_log_response_tap_preserves_first_failure_reason_after_finish() {
    let probe = RouteRequestLogProbe::detached_test_probe();
    let mut tap = RequestLogResponseTap::new(probe.clone());
    tap.observe(&Bytes::from_static(
        b"data: {\"type\":\"response.completed\",\"usage\":{\"input_tokens\":\"bad\"}}\n\n",
    ));
    tap.finish();
    tap.observe(&Bytes::from_static(
        b"data: {\"type\":\"response.completed\",\"usage\":{\"input_tokens\":99,\"output_tokens\":1}}\n\n",
    ));

    assert_eq!(probe.token_usage_for_test().total_tokens, None);
    let (_, _, unavailable_reason) = probe.projected_metadata_for_test();
    assert_eq!(unavailable_reason.as_deref(), Some("invalid_token_usage"));
}

fn client_tool_search_definition() -> Value {
    json!({
        "type":"tool_search",
        "execution":"client",
        "description":"Search the client tool catalog",
        "parameters":{
            "type":"object",
            "properties":{"goal":{"type":"string"}},
            "required":["goal"],
            "additionalProperties":false
        }
    })
}

pub(super) fn router_config(base_url: String) -> (CodeyConfig, String, String) {
    let mut route = ProviderProfile::new("Relay");
    route.id = "route-a".into();
    route.base_url = base_url;
    route.api_key = "sk-upstream".into();
    route.normalize();
    let provider_id = route.provider_id().to_string();
    let model = "provider-model".to_string();
    let mut config = CodeyConfig {
        active_profile_id: route.id.clone(),
        profiles: vec![route],
        ..CodeyConfig::default()
    }
    .normalize();
    config
        .selected_models_by_provider
        .insert(provider_id.clone(), vec![model.clone()]);
    (config, provider_id, model)
}

#[test]
fn outbound_proxy_matcher_detects_effective_proxy_for_official_route() {
    let proxied = SystemProxyMatcher::builder()
        .https("http://127.0.0.1:7890")
        .build();
    assert!(outbound_proxy_applies_to_url_with_matcher(
        CHATGPT_CODEX_BASE_URL,
        &proxied
    ));

    let bypassed = SystemProxyMatcher::builder()
        .https("http://127.0.0.1:7890")
        .no("chatgpt.com")
        .build();
    assert!(!outbound_proxy_applies_to_url_with_matcher(
        CHATGPT_CODEX_BASE_URL,
        &bypassed
    ));

    let http_only = SystemProxyMatcher::builder()
        .http("http://127.0.0.1:7890")
        .build();
    assert!(!outbound_proxy_applies_to_url_with_matcher(
        CHATGPT_CODEX_BASE_URL,
        &http_only
    ));
}

pub(super) async fn connect_router_websocket(
    endpoint: &RuntimeRouterEndpoint,
) -> WebSocketStream<MaybeTlsStream<TcpStream>> {
    connect_router_websocket_with_headers(endpoint, &[]).await
}

pub(super) async fn connect_router_websocket_with_headers(
    endpoint: &RuntimeRouterEndpoint,
    headers: &[(&str, &str)],
) -> WebSocketStream<MaybeTlsStream<TcpStream>> {
    let url = format!(
        "{}/responses",
        endpoint.base_url.replacen("http://", "ws://", 1)
    );
    let mut request = url.into_client_request().unwrap();
    request.headers_mut().insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {}", endpoint.token)).unwrap(),
    );
    for (name, value) in headers {
        request.headers_mut().insert(
            HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_str(value).unwrap(),
        );
    }
    connect_async_with_config(request, None, false)
        .await
        .unwrap()
        .0
}

pub(super) async fn local_websocket_pair() -> (
    BudgetedWebSocket,
    WebSocketStream<MaybeTlsStream<TcpStream>>,
) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = async {
        let (stream, _) = listener.accept().await.unwrap();
        let stream = WebSocketIngress::new(
            stream,
            Arc::new(Semaphore::new(REQUEST_BODY_BUDGET_PERMITS)),
        );
        BudgetedWebSocket::new(
            tokio_tungstenite::accept_async_with_config(
                stream,
                Some(downstream_websocket_config()),
            )
            .await
            .unwrap(),
        )
    };
    let client = async {
        connect_async_with_config(format!("ws://{address}/responses"), None, false)
            .await
            .unwrap()
            .0
    };
    tokio::join!(server, client)
}

pub(super) async fn send_router_websocket_request(
    socket: &mut WebSocketStream<MaybeTlsStream<TcpStream>>,
    model: &str,
    input: &str,
) -> Vec<Value> {
    send_router_websocket_request_on_stream(socket, model, input, None).await
}

async fn send_router_websocket_request_on_stream(
    socket: &mut WebSocketStream<MaybeTlsStream<TcpStream>>,
    model: &str,
    input: &str,
    stream_id: Option<&str>,
) -> Vec<Value> {
    let mut request = json!({
        "type":"response.create",
        "model":model,
        "input":input,
    });
    if let Some(stream_id) = stream_id {
        request
            .as_object_mut()
            .unwrap()
            .insert("stream_id".into(), Value::String(stream_id.into()));
    }
    socket
        .send(WebSocketMessage::Text(
            serde_json::to_string(&request).unwrap().into(),
        ))
        .await
        .unwrap();
    read_router_websocket_turn(socket).await
}

async fn read_router_websocket_turn(
    socket: &mut WebSocketStream<MaybeTlsStream<TcpStream>>,
) -> Vec<Value> {
    let mut events = Vec::new();
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let WebSocketMessage::Text(text) = message else {
            continue;
        };
        let event = serde_json::from_str::<Value>(text.as_str()).unwrap();
        let terminal = responses_event_is_terminal(&event);
        events.push(event);
        if terminal {
            return events;
        }
    }
}

async fn write_test_http_chunk(stream: &mut TcpStream, payload: &str) {
    stream
        .write_all(format!("{:x}\r\n", payload.len()).as_bytes())
        .await
        .unwrap();
    stream.write_all(payload.as_bytes()).await.unwrap();
    stream.write_all(b"\r\n").await.unwrap();
    stream.flush().await.unwrap();
}

#[tokio::test]
async fn local_router_errors_expose_a_safe_request_id_for_correlation() {
    let (mut reader, mut writer) = tokio::io::duplex(4096);
    ROUTER_REQUEST_ID
        .scope("request-123".to_string(), async {
            write_text_error_response(&mut writer, 504, "upstream_timeout", "上游响应超时")
                .await
                .unwrap();
        })
        .await;
    drop(writer);
    let mut response = String::new();
    reader.read_to_string(&mut response).await.unwrap();

    assert!(response.contains("x-codey-request-id: request-123\r\n"));
    assert!(response.contains("请求 ID：request-123"));
}

#[test]
fn runtime_endpoint_validation_allows_http_but_rejects_url_credentials() {
    assert!(responses_endpoint("http://api.example.com/v1").is_ok());
    assert!(responses_endpoint("https://user:pass@api.example.com/v1").is_err());
    assert!(responses_endpoint("http://127.0.0.1:11434/v1").is_ok());
    assert_eq!(
        responses_websocket_endpoint("https://api.example.com/v1").unwrap(),
        "wss://api.example.com/v1/responses"
    );
    assert_eq!(
        responses_websocket_endpoint("http://127.0.0.1:11434/v1").unwrap(),
        "ws://127.0.0.1:11434/v1/responses"
    );
}

#[test]
fn upstream_websocket_handshake_carries_route_auth_and_beta_header() {
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer route-key"));
    headers.insert(
        HeaderName::from_static(CHATGPT_ACCOUNT_ID_HEADER),
        HeaderValue::from_static("account-test"),
    );
    headers.insert(
        HeaderName::from_static("openai-beta"),
        HeaderValue::from_static("another_feature=v1"),
    );

    let request = upstream_websocket_request("wss://relay.example/v1/responses", &headers).unwrap();

    assert_eq!(request.uri().path(), "/v1/responses");
    assert_eq!(request.headers()[AUTHORIZATION], "Bearer route-key");
    assert_eq!(request.headers()[CHATGPT_ACCOUNT_ID_HEADER], "account-test");
    let beta = request.headers()["openai-beta"].to_str().unwrap();
    assert!(beta.contains("another_feature=v1"));
    assert!(beta.contains(RESPONSES_WEBSOCKET_BETA));
}

#[tokio::test]
async fn upstream_websocket_connection_disables_nagle() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let _ = socket.next().await;
    });

    let mut socket = connect_upstream_responses_websocket(
        &format!("ws://{address}/v1/responses"),
        &HeaderMap::new(),
        None,
    )
    .await
    .unwrap();
    let MaybeTlsStream::Plain(stream) = socket.get_ref() else {
        panic!("loopback WebSocket must use a plain TCP stream");
    };
    assert!(stream.nodelay().unwrap());

    socket.close(None).await.unwrap();
    server.await.unwrap();
}

#[test]
fn upstream_websocket_sse_wrapper_parser_accepts_complete_and_unterminated_frames() {
    let text = concat!(
        "event: response.created\n",
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-sse\"}}\n\n",
        "event: response.output_text.delta\r\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}"
    );

    let events = parse_responses_websocket_sse_events(text).unwrap();

    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["type"], "response.created");
    assert_eq!(events[0]["response"]["id"], "resp-sse");
    assert_eq!(events[1]["type"], "response.output_text.delta");
    assert_eq!(events[1]["delta"], "ok");
}

#[allow(clippy::result_large_err)]
#[tokio::test]
async fn upstream_websocket_normalizes_sse_wrapped_events_to_json_frames() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (stream, _) = upstream.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        assert!(matches!(
            socket.next().await.unwrap().unwrap(),
            WebSocketMessage::Text(_)
        ));
        for event in [
            json!({
                "type":"response.created",
                "response":{
                    "id":"resp-sse-wrapped",
                    "object":"response",
                    "status":"in_progress",
                    "output":[],
                }
            }),
            json!({
                "type":"response.completed",
                "response":{
                    "id":"resp-sse-wrapped",
                    "object":"response",
                    "status":"completed",
                    "output":[],
                }
            }),
        ] {
            let event_type = event["type"].as_str().unwrap();
            let frame = format!(
                "event: {event_type}\ndata: {}\n\n",
                serde_json::to_string(&event).unwrap()
            );
            socket
                .send(WebSocketMessage::Text(frame.into()))
                .await
                .unwrap();
        }
    });

    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].supports_websockets = true;
    let snapshot = RouterSnapshot::from_config(&config);
    let route = Arc::clone(&snapshot.routes[&provider_id]);
    let (downstream_socket, mut downstream_peer) = local_websocket_pair().await;
    let mut downstream = WebSocketResponsesDownstream::new(downstream_socket);
    let mut body = json!({"model":model,"input":"hello"});

    assert_eq!(
        downstream
            .proxy_upstream_websocket(&route, &HeaderMap::new(), &mut body, false, None)
            .await
            .unwrap(),
        UpstreamWebSocketAttempt::Completed
    );

    let mut received = Vec::new();
    for _ in 0..2 {
        let WebSocketMessage::Text(text) = downstream_peer.next().await.unwrap().unwrap() else {
            panic!("expected downstream JSON text frame");
        };
        received.push(serde_json::from_str::<Value>(text.as_str()).unwrap());
    }
    assert_eq!(received[0]["type"], "response.created");
    assert_eq!(received[1]["type"], "response.completed");
    assert!(
        downstream
            .upstream
            .as_ref()
            .unwrap()
            .response_ids
            .contains(&Sha256::digest(b"resp-sse-wrapped").into())
    );
    upstream_task.await.unwrap();
}

#[tokio::test]
async fn websocket_http_fallback_parses_sse_with_a_json_content_type() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let first_sse = concat!(
        "event: response.created\n",
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-mislabeled\",\"object\":\"response\",\"status\":\"in_progress\",\"output\":[]}}\n\n"
    );
    let final_sse = concat!(
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-mislabeled\",\"object\":\"response\",\"status\":\"completed\",\"output\":[]}}\n\n"
    );
    let (first_event_sent, first_event_observed) = oneshot::channel();
    let (release_upstream, wait_for_release) = oneshot::channel();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let mut request = [0_u8; 1024];
        let _ = stream.read(&mut request).await.unwrap();
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        write_test_http_chunk(&mut stream, first_sse).await;
        first_event_sent.send(()).unwrap();
        wait_for_release.await.unwrap();
        write_test_http_chunk(&mut stream, final_sse).await;
        stream.write_all(b"0\r\n\r\n").await.unwrap();
    });
    let response = reqwest::get(format!("http://{upstream_address}/responses"))
        .await
        .unwrap();
    let (downstream_socket, mut downstream_peer) = local_websocket_pair().await;
    let mut downstream = WebSocketResponsesDownstream::new(downstream_socket);
    let proxy_task = tokio::spawn(async move {
        proxy_native_response_to_websocket(&mut downstream, response, None)
            .await
            .unwrap();
    });

    first_event_observed.await.unwrap();
    let WebSocketMessage::Text(text) =
        tokio::time::timeout(Duration::from_secs(2), downstream_peer.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    else {
        panic!("expected downstream JSON text frame");
    };
    let event = serde_json::from_str::<Value>(text.as_str()).unwrap();
    assert_eq!(event["type"], "response.created");
    assert_eq!(event["response"]["id"], "resp-mislabeled");

    release_upstream.send(()).unwrap();
    let WebSocketMessage::Text(text) = downstream_peer.next().await.unwrap().unwrap() else {
        panic!("expected downstream JSON text frame");
    };
    let event = serde_json::from_str::<Value>(text.as_str()).unwrap();
    assert_eq!(event["type"], "response.completed");
    assert_eq!(event["response"]["id"], "resp-mislabeled");
    proxy_task.await.unwrap();
    upstream_task.await.unwrap();
}

#[test]
fn websocket_error_events_are_terminal_and_connection_limits_force_reconnect() {
    let request_error = json!({
        "type":"error",
        "error":{"code":"invalid_stream_id"},
    });
    assert!(responses_event_is_terminal(&request_error));
    assert!(responses_websocket_connection_is_reusable(&request_error));

    let connection_limit = json!({
        "type":"error",
        "error":{"code":"websocket_connection_limit_reached"},
    });
    assert!(responses_event_is_terminal(&connection_limit));
    assert!(!responses_websocket_connection_is_reusable(
        &connection_limit
    ));
}

#[tokio::test]
async fn websocket_http_fallback_decodes_gzip_json_and_sse() {
    let response = r#"{"id":"resp-gzip","object":"response","status":"completed","output":[]}"#;
    let sse = format!("data: {{\"type\":\"response.completed\",\"response\":{response}}}\n\n");
    for (content_type, body) in [
        ("application/json", response),
        ("text/event-stream", sse.as_str()),
        ("text/event-stream", sse.trim_end()),
        // 保留对响应类型标注错误但正文合法的上游的兼容。
        ("text/html", response),
        ("application/json", sse.as_str()),
    ] {
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = upstream.local_addr().unwrap();
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut encoder, body.as_bytes()).unwrap();
        let compressed = encoder.finish().unwrap();
        let upstream_task = tokio::spawn(async move {
            let (mut socket, _) = upstream.accept().await.unwrap();
            read_http_request(&mut socket).await.unwrap();
            socket.write_all(format!(
                "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-encoding: gzip\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                compressed.len()
            ).as_bytes()).await.unwrap();
            socket.write_all(&compressed).await.unwrap();
        });
        let response = upstream_http_client_builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://{address}/responses"))
            .send()
            .await
            .unwrap();
        // 解压后的正文不能继续带压缩长度或编码，避免 HTTP 下游重复解压。
        assert!(
            response
                .headers()
                .get(reqwest::header::CONTENT_ENCODING)
                .is_none()
        );
        assert!(
            response
                .headers()
                .get(reqwest::header::CONTENT_LENGTH)
                .is_none()
        );
        let (socket, mut peer) = local_websocket_pair().await;
        let mut downstream = WebSocketResponsesDownstream::new(socket);
        proxy_native_response_to_websocket(&mut downstream, response, None)
            .await
            .unwrap();
        loop {
            let WebSocketMessage::Text(text) =
                tokio::time::timeout(Duration::from_secs(2), peer.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap()
            else {
                panic!("expected a JSON event");
            };
            let event: Value = serde_json::from_str(text.as_str()).unwrap();
            assert_ne!(event["type"], "response.failed");
            if event["type"] == "response.completed" {
                assert_eq!(event["response"]["id"], "resp-gzip");
                break;
            }
        }
        upstream_task.await.unwrap();
    }
}

#[tokio::test]
async fn websocket_http_fallback_gzip_html_marks_failed_despite_http_200() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = upstream.local_addr().unwrap();
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut encoder, b"<html>private gateway page</html>").unwrap();
    let compressed = encoder.finish().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut socket, _) = upstream.accept().await.unwrap();
        read_http_request(&mut socket).await.unwrap();
        socket.write_all(format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\ncontent-encoding: gzip\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            compressed.len()
        ).as_bytes()).await.unwrap();
        socket.write_all(&compressed).await.unwrap();
    });
    let response = upstream_http_client_builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{address}/responses"))
        .send()
        .await
        .unwrap();
    let (socket, mut peer) = local_websocket_pair().await;
    let mut downstream = WebSocketResponsesDownstream::new(socket);
    let probe = RouteRequestLogProbe::detached_test_probe();
    let lifecycle_failure = super::lifecycle::CURRENT_LIFECYCLE_FAILURE
        .scope(std::cell::RefCell::new(None), async {
            let result =
                proxy_native_response_to_websocket(&mut downstream, response, Some(&probe)).await;
            result.as_ref().unwrap();
            let (status, code, _) = probe.projected_metadata_for_test();
            assert_eq!(status.as_deref(), Some("failed"));
            assert_eq!(code.as_deref(), Some("upstream_protocol_error"));
            let observed = ObservedResponsesDownstream::new(&mut downstream, Some(probe.clone()));
            observed.finish_result(&result, "downstream_proxy_write_failed");
            super::lifecycle::CURRENT_LIFECYCLE_FAILURE.with(|failure| failure.borrow().clone())
        })
        .await;
    assert_eq!(
        lifecycle_failure,
        Some((502, "upstream_protocol_error".into()))
    );
    // 成功写出错误事件后的外层收尾不能把失败状态改成成功。
    let (status, _, _) = probe.projected_metadata_for_test();
    assert_eq!(status.as_deref(), Some("failed"));
    let WebSocketMessage::Text(text) = peer.next().await.unwrap().unwrap() else {
        panic!("expected an error event");
    };
    let event: Value = serde_json::from_str(text.as_str()).unwrap();
    assert_eq!(event["type"], "response.failed");
    assert_eq!(event["response"]["error"]["codey"]["httpStatus"], 502);
    let message = event["response"]["error"]["message"].as_str().unwrap();
    assert!(message.contains("HTTP 200"), "{message}");
    assert!(message.contains("text/html"), "{message}");
    assert!(!message.contains("private gateway page"), "{message}");
    assert!(!message.contains('\u{fffd}'), "{message}");
    assert!(
        tokio::time::timeout(Duration::from_millis(50), peer.next())
            .await
            .is_err()
    );
    upstream_task.await.unwrap();
}

#[tokio::test]
async fn upstream_websocket_idle_read_is_reported_as_an_upstream_timeout() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let (received_sender, received) = oneshot::channel();
    let upstream_task = tokio::spawn(async move {
        let (stream, _) = upstream.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket.next().await.unwrap().unwrap();
        received_sender.send(()).unwrap();
        // 持有连接但不读取也不回复 Pong，模拟静默断链或无响应对端。
        std::future::pending::<()>().await;
    });

    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].supports_websockets = true;
    let snapshot = RouterSnapshot::from_config(&config);
    let route = Arc::clone(&snapshot.routes[&provider_id]);
    let (downstream_socket, _downstream_peer) = local_websocket_pair().await;
    let mut downstream = WebSocketResponsesDownstream::new(downstream_socket);
    let mut body = json!({"model":model,"input":"hello"});
    let headers = HeaderMap::new();
    let proxy = downstream.proxy_upstream_websocket(&route, &headers, &mut body, false, None);
    tokio::pin!(proxy);
    tokio::select! {
        result = &mut proxy => panic!("upstream sent no events: {result:?}"),
        _ = received => {}
    }
    tokio::time::pause();
    let start = tokio::time::Instant::now();
    let error = proxy.await.unwrap_err();

    assert!(error.is::<UpstreamReadIdleTimeout>(), "{error:#}");
    assert!(is_upstream_timeout_error(&error));
    assert!(
        start.elapsed()
            <= UPSTREAM_WEBSOCKET_HEARTBEAT_INTERVAL
                + UPSTREAM_WEBSOCKET_PONG_TIMEOUT
                + Duration::from_secs(1)
    );
    upstream_task.abort();
}

#[tokio::test]
async fn upstream_websocket_in_turn_heartbeat_sends_ping_accepts_pong_and_completes() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (stream, _) = upstream.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();

        let first = socket.next().await.unwrap().unwrap();
        assert!(matches!(first, WebSocketMessage::Text(_)));
        socket
            .send(WebSocketMessage::Text(
                json!({
                    "type": "response.completed",
                    "response": { "id": "resp_1", "status": "completed", "output": [] }
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();

        let second = socket.next().await.unwrap().unwrap();
        assert!(matches!(second, WebSocketMessage::Text(_)));
        let heartbeat = tokio::time::timeout(Duration::from_secs(2), socket.next())
            .await
            .expect("client should send in-turn Ping when heartbeat interval is due")
            .unwrap()
            .unwrap();
        let WebSocketMessage::Ping(payload) = heartbeat else {
            panic!("expected in-turn WebSocket Ping, got {heartbeat:?}");
        };
        socket.send(WebSocketMessage::Pong(payload)).await.unwrap();
        socket
            .send(WebSocketMessage::Text(
                json!({
                    "type": "response.completed",
                    "response": { "id": "resp_2", "status": "completed", "output": [] }
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
    });

    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].supports_websockets = true;
    let snapshot = RouterSnapshot::from_config(&config);
    let route = Arc::clone(&snapshot.routes[&provider_id]);
    let (downstream_socket, _downstream_peer) = local_websocket_pair().await;
    let mut downstream = WebSocketResponsesDownstream::new(downstream_socket);
    let headers = HeaderMap::new();

    let mut body1 = json!({"model":model,"input":"turn 1"});
    let first_attempt = downstream
        .proxy_upstream_websocket(&route, &headers, &mut body1, false, None)
        .await
        .unwrap();
    assert!(matches!(first_attempt, UpstreamWebSocketAttempt::Completed));
    assert!(downstream.upstream.is_some());

    downstream.upstream.as_mut().unwrap().liveness = UpstreamWebSocketLiveness::new(
        tokio::time::Instant::now().into_std() - UPSTREAM_WEBSOCKET_HEARTBEAT_INTERVAL,
    );

    let mut body2 = json!({"model":model,"input":"turn 2"});
    let second_attempt = downstream
        .proxy_upstream_websocket(&route, &headers, &mut body2, false, None)
        .await
        .unwrap();
    assert!(matches!(
        second_attempt,
        UpstreamWebSocketAttempt::Completed
    ));
    assert!(
        downstream
            .upstream
            .as_ref()
            .unwrap()
            .liveness
            .heartbeat_sent_at
            .is_none()
    );
    upstream_task.await.unwrap();
}

#[test]
fn upstream_websocket_liveness_sends_heartbeat_and_expires_missing_pong() {
    let connected_at = Instant::now();
    let mut liveness = UpstreamWebSocketLiveness::new(connected_at);

    assert_eq!(
        liveness.maintenance_deadline(),
        connected_at + UPSTREAM_WEBSOCKET_HEARTBEAT_INTERVAL
    );
    assert_eq!(
        liveness.maintenance_action(
            connected_at + UPSTREAM_WEBSOCKET_HEARTBEAT_INTERVAL - Duration::from_millis(1)
        ),
        UpstreamWebSocketMaintenanceAction::None
    );
    let heartbeat_at = connected_at + UPSTREAM_WEBSOCKET_HEARTBEAT_INTERVAL;
    assert_eq!(
        liveness.maintenance_action(heartbeat_at),
        UpstreamWebSocketMaintenanceAction::SendPing
    );

    liveness.record_heartbeat_sent(heartbeat_at);
    liveness.record_activity(heartbeat_at + Duration::from_secs(1));
    assert_eq!(liveness.heartbeat_sent_at, Some(heartbeat_at));
    assert_eq!(
        liveness.maintenance_deadline(),
        heartbeat_at + UPSTREAM_WEBSOCKET_PONG_TIMEOUT
    );
    assert_eq!(
        liveness.maintenance_action(
            heartbeat_at + UPSTREAM_WEBSOCKET_PONG_TIMEOUT - Duration::from_millis(1)
        ),
        UpstreamWebSocketMaintenanceAction::None
    );
    assert_eq!(
        liveness.maintenance_action(heartbeat_at + UPSTREAM_WEBSOCKET_PONG_TIMEOUT),
        UpstreamWebSocketMaintenanceAction::Drop
    );

    let pong_at = heartbeat_at + Duration::from_secs(1);
    liveness.record_pong(pong_at);
    assert!(liveness.heartbeat_sent_at.is_none());
    assert_eq!(
        liveness.maintenance_deadline(),
        pong_at + UPSTREAM_WEBSOCKET_HEARTBEAT_INTERVAL
    );
    assert_eq!(
        liveness.maintenance_action(connected_at + UPSTREAM_WEBSOCKET_MAX_REUSE_AGE),
        UpstreamWebSocketMaintenanceAction::Drop
    );
}

#[test]
fn upstream_websocket_backoff_is_shared_and_scoped_to_route_and_auth() {
    let now = Instant::now();
    let mut backoffs = UpstreamWebSocketBackoffs::default();
    let key = UpstreamWebSocketBackoffKey::new(
        "route-a",
        "wss://a.example/responses",
        UpstreamWebSocketAuthIdentity::default(),
    );
    let mut retry_at = now;
    for (index, seconds) in [5, 15, 30, 60, 60].into_iter().enumerate() {
        let expected = (index as u32 + 1, Duration::from_secs(seconds));
        assert_eq!(backoffs.record_failure(key.clone(), retry_at), expected);
        let deadline = retry_at + expected.1;
        assert!(backoffs.is_backing_off(&key, retry_at));
        // A burst of failures must neither escalate nor extend this interval.
        for _ in 0..16 {
            assert_eq!(
                backoffs.record_failure(key.clone(), retry_at + Duration::from_secs(1)),
                (expected.0, expected.1 - Duration::from_secs(1))
            );
        }
        assert_eq!(backoffs.entries[&key].until, deadline);
        assert!(!backoffs.is_backing_off(&key, deadline));
        retry_at = deadline;
    }
    assert_eq!(
        backoffs.record_failure(key.clone(), retry_at + Duration::from_secs(61)),
        (1, Duration::from_secs(5))
    );

    let changed_url = UpstreamWebSocketBackoffKey::new(
        "route-a",
        "wss://b.example/responses",
        UpstreamWebSocketAuthIdentity::default(),
    );
    assert!(!backoffs.is_backing_off(&changed_url, now));
    let changed_route = UpstreamWebSocketBackoffKey::new(
        "route-b",
        "wss://a.example/responses",
        UpstreamWebSocketAuthIdentity::default(),
    );
    assert!(!backoffs.is_backing_off(&changed_route, now));
    let changed_auth = UpstreamWebSocketBackoffKey::new(
        "route-a",
        "wss://a.example/responses",
        UpstreamWebSocketAuthIdentity {
            authorization: Some([7; 32]),
            account_id: Some([9; 32]),
        },
    );
    assert!(!backoffs.is_backing_off(&changed_auth, now));

    backoffs.record_success(&key);
    assert!(!backoffs.is_backing_off(&key, now));

    backoffs.record_unsupported(key.clone(), now);
    backoffs.record_failure(key.clone(), now + Duration::from_secs(1));
    assert!(backoffs.entries[&key].unsupported);
    assert_eq!(
        backoffs.entries[&key].until,
        now + UPSTREAM_WEBSOCKET_UNSUPPORTED_TTL
    );
    assert!(backoffs.is_backing_off(
        &key,
        now + UPSTREAM_WEBSOCKET_UNSUPPORTED_TTL - Duration::from_secs(1)
    ));
    assert!(!backoffs.is_backing_off(&key, now + UPSTREAM_WEBSOCKET_UNSUPPORTED_TTL));
}

#[test]
fn only_endpoint_capability_statuses_use_long_websocket_backoff() {
    for status in [
        WebSocketStatusCode::NOT_FOUND,
        WebSocketStatusCode::METHOD_NOT_ALLOWED,
        WebSocketStatusCode::GONE,
        WebSocketStatusCode::NOT_IMPLEMENTED,
    ] {
        let response = tokio_tungstenite::tungstenite::http::Response::builder()
            .status(status)
            .body(None::<Vec<u8>>)
            .unwrap();
        let error =
            anyhow::Error::new(WebSocketError::Http(response)).context("wrapped websocket failure");
        assert!(upstream_websocket_endpoint_is_unsupported(&error));
    }
    for status in [
        WebSocketStatusCode::UNAUTHORIZED,
        WebSocketStatusCode::FORBIDDEN,
        WebSocketStatusCode::TOO_MANY_REQUESTS,
        WebSocketStatusCode::INTERNAL_SERVER_ERROR,
    ] {
        let response = tokio_tungstenite::tungstenite::http::Response::builder()
            .status(status)
            .body(None::<Vec<u8>>)
            .unwrap();
        let error = anyhow::Error::new(WebSocketError::Http(response));
        assert!(!upstream_websocket_endpoint_is_unsupported(&error));
    }
}

// 【自动化测试】本地路由 - 热更新送达失败时退回原快照，不覆盖之后装入的快照
#[tokio::test]
async fn failed_delivery_reverts_only_its_own_router_snapshot() {
    let (config, provider_id, model) = router_config("http://127.0.0.1:9/v1".into());
    let router = LocalRouter::start(&config).await.unwrap();
    let original = router.snapshot.read().unwrap().model_ids().to_vec();
    let mut added = config.clone();
    added.selected_models_by_provider.insert(
        provider_id.clone(),
        vec![model.clone(), "added-model".into()],
    );
    let current_models = || router.snapshot.read().unwrap().model_ids().to_vec();

    let swap = router.update_config(&added);
    assert_ne!(current_models(), original);
    assert!(router.revert_config(swap));
    assert_eq!(current_models(), original);

    let stale = router.update_config(&added);
    let newer = current_models();
    router.update_config(&added);
    assert!(!router.revert_config(stale));
    assert_eq!(current_models(), newer);
    router.stop().await.unwrap();
}

#[tokio::test]
async fn router_config_update_invalidates_only_changed_websocket_routes() {
    let (mut config, provider_id, _) = router_config("http://127.0.0.1:9/v1".into());
    config.profiles[0].supports_websockets = true;
    let router = LocalRouter::start(&config).await.unwrap();
    let now = Instant::now();
    let snapshot = RouterSnapshot::from_config(&config);
    let key = UpstreamWebSocketBackoffKey::for_route(
        &snapshot.routes[&provider_id],
        "ws://127.0.0.1:9/v1/responses",
        UpstreamWebSocketAuthIdentity::default(),
    );
    router
        .websocket_backoffs
        .lock()
        .unwrap()
        .record_unsupported(key.clone(), now);
    assert!(router.websocket_backoffs.lock().unwrap().is_backing_off(
        &key,
        now + UPSTREAM_WEBSOCKET_UNSUPPORTED_TTL - Duration::from_secs(1)
    ));

    router.update_config(&config);
    assert!(
        router
            .websocket_backoffs
            .lock()
            .unwrap()
            .is_backing_off(&key, now)
    );
    config.profiles[0].supports_websockets = false;
    router.update_config(&config);

    assert!(
        !router
            .websocket_backoffs
            .lock()
            .unwrap()
            .is_backing_off(&key, now)
    );
    router.stop().await.unwrap();
}

#[tokio::test]
async fn idle_cached_upstream_heartbeat_confirms_socket_before_next_request() {
    let (downstream_socket, mut downstream_peer) = local_websocket_pair().await;
    let (mut upstream_peer, upstream_socket) = local_websocket_pair().await;
    let heartbeat_due_at = Instant::now() - UPSTREAM_WEBSOCKET_HEARTBEAT_INTERVAL;
    let mut downstream = WebSocketResponsesDownstream::new(downstream_socket);
    downstream.upstream = Some(CachedUpstreamWebSocket {
        route_id: "route-a".to_string(),
        url: "ws://upstream.example/responses".to_string(),
        auth_identity: UpstreamWebSocketAuthIdentity::default(),
        response_ids: VecDeque::new(),
        config_identity: [0; 32],
        liveness: UpstreamWebSocketLiveness::new(heartbeat_due_at),
        socket: upstream_socket,
    });

    let next_message = tokio::spawn(async move {
        let message = downstream.next_message().await.unwrap();
        (message, downstream)
    });
    let heartbeat = tokio::time::timeout(Duration::from_secs(1), upstream_peer.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let WebSocketMessage::Ping(payload) = heartbeat else {
        panic!("expected an idle upstream Ping");
    };
    upstream_peer
        .send(WebSocketMessage::Pong(payload))
        .await
        .unwrap();
    downstream_peer
        .send(WebSocketMessage::Text("next request".into()))
        .await
        .unwrap();

    let (message, downstream) = tokio::time::timeout(Duration::from_secs(1), next_message)
        .await
        .unwrap()
        .unwrap();
    let Some(BudgetedWebSocketMessage {
        message: WebSocketMessage::Text(text),
        ..
    }) = message
    else {
        panic!("expected the downstream request after Pong");
    };
    assert_eq!(text, "next request");
    let cached = downstream
        .upstream
        .expect("confirmed socket must stay cached");
    assert!(cached.liveness.heartbeat_sent_at.is_none());
}

#[tokio::test]
async fn idle_cached_upstream_pong_timeout_drops_socket_before_next_request() {
    let (downstream_socket, mut downstream_peer) = local_websocket_pair().await;
    let (_upstream_peer, upstream_socket) = local_websocket_pair().await;
    let now = Instant::now();
    let mut liveness = UpstreamWebSocketLiveness::new(now - Duration::from_secs(20));
    liveness.heartbeat_sent_at = Some(now - UPSTREAM_WEBSOCKET_PONG_TIMEOUT);
    let mut downstream = WebSocketResponsesDownstream::new(downstream_socket);
    downstream.upstream = Some(CachedUpstreamWebSocket {
        route_id: "route-a".to_string(),
        url: "ws://upstream.example/responses".to_string(),
        auth_identity: UpstreamWebSocketAuthIdentity::default(),
        response_ids: VecDeque::new(),
        config_identity: [0; 32],
        liveness,
        socket: upstream_socket,
    });

    downstream_peer
        .send(WebSocketMessage::Text("next request".into()))
        .await
        .unwrap();
    let message = tokio::time::timeout(Duration::from_secs(1), downstream.next_message())
        .await
        .unwrap()
        .unwrap();

    assert!(matches!(
        message,
        Some(BudgetedWebSocketMessage {
            message: WebSocketMessage::Text(_),
            ..
        })
    ));
    assert!(downstream.upstream.is_none());
}

#[test]
fn router_snapshot_routes_compact_through_each_protocol_endpoint() {
    let (mut config, _, _) = router_config("https://relay.example/v1".into());
    config.profiles[0].supports_websockets = true;
    let responses = RouterSnapshot::from_config(&config);
    assert!(responses.routes["route-a"].supports_websockets);
    assert_eq!(
        responses.routes["route-a"]
            .upstream_compact_url
            .as_ref()
            .unwrap(),
        "https://relay.example/v1/responses/compact"
    );

    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    let chat = RouterSnapshot::from_config(&config);
    assert!(!chat.routes["route-a"].supports_websockets);
    assert_eq!(
        chat.routes["route-a"]
            .upstream_compact_url
            .as_ref()
            .unwrap(),
        "https://relay.example/v1/chat/completions"
    );

    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES.into();
    let anthropic = RouterSnapshot::from_config(&config);
    assert_eq!(
        anthropic.routes["route-a"]
            .upstream_compact_url
            .as_ref()
            .unwrap(),
        "https://relay.example/v1/messages"
    );
}

#[tokio::test]
async fn websocket_rejected_message_reports_type_without_echoing_payload() {
    let (config, _, _) = router_config("http://127.0.0.1:9/v1".into());
    let router = LocalRouter::start(&config).await.unwrap();
    let mut socket = connect_router_websocket(&router.endpoint()).await;
    for (mut request, expected) in [
        (
            json!({"type":"response.cancel"}),
            "收到事件类型 response.cancel",
        ),
        (json!({}), "缺少 type 字段"),
        (json!({"type":null}), "type 字段必须为字符串"),
        (
            json!({"type":{"private":"private-input"}}),
            "type 字段必须为字符串",
        ),
        (
            json!({"type":"response.steer\nprivate-input"}),
            "type 不是有效的事件标识",
        ),
        (json!({"type":"x".repeat(65)}), "type 不是有效的事件标识"),
    ] {
        request["input"] = json!("private-input");
        socket
            .send(WebSocketMessage::Text(request.to_string().into()))
            .await
            .unwrap();
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let WebSocketMessage::Text(text) = message else {
            panic!("expected failure event")
        };
        let event: Value = serde_json::from_str(text.as_str()).unwrap();
        assert_eq!(event["type"], "response.failed");
        assert_eq!(
            event["response"]["error"]["codey"]["errorCode"],
            "unsupported_websocket_message"
        );
        assert!(
            event["response"]["error"]["message"]
                .as_str()
                .unwrap()
                .contains(expected)
        );
        assert!(!text.contains("private-input"));
    }
    socket.close(None).await.unwrap();
    router.stop().await.unwrap();
}

#[path = "steering_tests.rs"]
mod steering_tests;

#[path = "websocket_backoff_tests.rs"]
mod websocket_backoff_tests;

#[allow(clippy::result_large_err)]
#[tokio::test]
async fn declared_responses_route_reuses_upstream_websocket() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let handshake = Arc::new(Mutex::new(None));
    let captured_handshake = Arc::clone(&handshake);
    let upstream_task = tokio::spawn(async move {
        let (stream, _) = upstream.accept().await.unwrap();
        let mut socket = accept_hdr_async_with_config(
            stream,
            move |request: &WebSocketRequest, response: WebSocketResponse| {
                *captured_handshake.lock().unwrap() = Some((
                    request.uri().path().to_string(),
                    request
                        .headers()
                        .get(AUTHORIZATION)
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_string),
                    request
                        .headers()
                        .get("openai-beta")
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_string),
                ));
                Ok(response)
            },
            None,
        )
        .await
        .unwrap();
        let mut requests = Vec::new();
        for sequence in 1..=2 {
            let message = socket.next().await.unwrap().unwrap();
            let WebSocketMessage::Text(text) = message else {
                panic!("expected text response.create");
            };
            let request = serde_json::from_str::<Value>(text.as_str()).unwrap();
            requests.push(request.clone());
            let response = json!({
                "id":format!("resp-{sequence}"),
                "object":"response",
                "status":"completed",
                "model":request["model"],
                "output":[],
            });
            socket
                .send(WebSocketMessage::Text(
                    serde_json::to_string(&json!({
                        "type":"response.created",
                        "response":{
                            "id":format!("resp-{sequence}"),
                            "object":"response",
                            "status":"in_progress",
                            "model":request["model"],
                            "output":[],
                        }
                    }))
                    .unwrap()
                    .into(),
                ))
                .await
                .unwrap();
            socket
                .send(WebSocketMessage::Text(
                    serde_json::to_string(&json!({
                        "type":"response.completed",
                        "response":response,
                    }))
                    .unwrap()
                    .into(),
                ))
                .await
                .unwrap();
        }
        requests
    });

    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].supports_websockets = true;
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    assert!(endpoint.supports_websockets);
    let alias = model_alias(&provider_id, &model);
    let mut socket = connect_router_websocket(&endpoint).await;

    let first =
        send_router_websocket_request_on_stream(&mut socket, &alias, "first", Some("main")).await;
    let second = send_router_websocket_request(&mut socket, &alias, "second").await;
    assert_eq!(first.last().unwrap()["type"], "response.completed");
    assert_eq!(second.last().unwrap()["type"], "response.completed");
    assert!(first.iter().all(|event| event["stream_id"] == "main"));
    assert!(second.iter().all(|event| event.get("stream_id").is_none()));

    socket.close(None).await.unwrap();
    let requests = upstream_task.await.unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["type"], "response.create");
    assert_eq!(requests[0]["model"], model);
    assert!(requests[0].get("stream").is_none());
    assert!(requests[0].get("background").is_none());
    assert!(requests[0].get("stream_id").is_none());
    assert_eq!(requests[1]["input"], "second");
    assert!(requests[1].get("stream_id").is_none());
    let handshake = handshake.lock().unwrap().clone().unwrap();
    assert_eq!(handshake.0, "/v1/responses");
    assert_eq!(handshake.1.as_deref(), Some("Bearer sk-upstream"));
    assert!(
        handshake
            .2
            .as_deref()
            .unwrap_or_default()
            .contains(RESPONSES_WEBSOCKET_BETA)
    );
    router.stop().await.unwrap();
}

#[tokio::test]
async fn official_web_search_declarations_keep_websocket_for_plain_continuations() {
    let auth_home = tempfile::tempdir().unwrap();
    let auth_path = auth_home.path().join("auth.json");
    std::fs::write(
        &auth_path,
        r#"{"auth_mode":"chatgpt","tokens":{"access_token":"test-access","account_id":"test-account"}}"#,
    )
    .unwrap();
    for tool_type in [
        "web_search",
        "web_search_preview",
        "web_search_2025_08_26",
        "web_search_preview_2025_03_11",
    ] {
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = upstream.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            let (stream, _) = upstream.accept().await.unwrap();
            let mut upstream_socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let mut requests = Vec::new();
            for sequence in 1..=2 {
                let message = tokio::time::timeout(Duration::from_secs(5), upstream_socket.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                let WebSocketMessage::Text(text) = message else {
                    panic!("expected response.create");
                };
                let body: Value = serde_json::from_str(text.as_str()).unwrap();
                upstream_socket
                    .send(WebSocketMessage::Text(
                        json!({
                            "type":"response.completed",
                            "response":{
                                "id":format!("resp-search-{sequence}"),
                                "status":"completed",
                                "model":body["model"],
                                "output":[{
                                    "type":"reasoning",
                                    "encrypted_content":"encrypted-reasoning",
                                    "summary":[]
                                }]
                            }
                        })
                        .to_string()
                        .into(),
                    ))
                    .await
                    .unwrap();
                requests.push(body);
            }
            requests
        });
        let (mut config, provider_id, model) = router_config(format!("http://{address}/v1"));
        config.profiles[0].supports_websockets = true;
        let router = LocalRouter::start(&config).await.unwrap();
        let mut snapshot = RouterSnapshot::from_config(&config);
        let route = Arc::make_mut(snapshot.routes.get_mut(&provider_id).unwrap());
        route.official_account = true;
        route.official_auth = Some(OfficialRouteAuth {
            account_id: "test-account".into(),
            email: None,
            path: auth_path.clone(),
            record_path: auth_path.clone(),
            siwc_path: None,
            accepts_incoming_authorization: false,
        });
        *router.snapshot.write().unwrap() = Arc::new(snapshot);
        let mut socket = connect_router_websocket(&router.endpoint()).await;
        let tools = json!([
            {"type":"function","name":"local_tool","parameters":{"type":"object"}},
            {"type":tool_type,"search_context_size":"high"}
        ]);
        for sequence in 1..=2 {
            let mut body = json!({
                "type":"response.create",
                "model":model_alias(&provider_id, &model),
                "input":format!("plain task {sequence}"),
                "tools":tools,
                "tool_choice":"auto"
            });
            if sequence == 2 {
                body["previous_response_id"] = json!("resp-search-1");
            }
            socket
                .send(WebSocketMessage::Text(body.to_string().into()))
                .await
                .unwrap();
            let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let WebSocketMessage::Text(text) = message else {
                panic!("expected response.completed");
            };
            let event: Value = serde_json::from_str(text.as_str()).unwrap();
            assert_eq!(event["type"], "response.completed", "{tool_type}: {event}");
            assert_eq!(event["response"]["id"], format!("resp-search-{sequence}"));
        }
        let requests = upstream_task.await.unwrap();
        assert_eq!(requests.len(), 2);
        for body in &requests {
            assert_eq!(body["type"], "response.create");
            assert_eq!(body["model"], model);
            assert_eq!(body["tools"], tools);
            assert_eq!(body["tool_choice"], "auto");
            assert!(body.get("stream").is_none());
        }
        assert_eq!(requests[1]["previous_response_id"], "resp-search-1");
        assert!(router.websocket_backoffs.lock().unwrap().entries.is_empty());
        socket.close(None).await.unwrap();
        router.stop().await.unwrap();
    }
}

#[tokio::test]
async fn official_opaque_history_continues_on_current_websocket_and_reconnects_over_http() {
    for output in [
        json!({"type":"web_search_call","status":"completed","action":{"type":"search","query":"test"}}),
        json!({"type":"file_search_call","status":"completed","queries":["test"]}),
        json!({"type":"compaction","encrypted_content":"encrypted-compaction"}),
    ] {
        let auth_home = tempfile::tempdir().unwrap();
        let auth_path = auth_home.path().join("auth.json");
        std::fs::write(
            &auth_path,
            r#"{"auth_mode":"chatgpt","tokens":{"access_token":"test-access","account_id":"test-account"}}"#,
        )
        .unwrap();
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = upstream.local_addr().unwrap();
        let expected_output = output.clone();
        let upstream_task = tokio::spawn(async move {
            let (stream, _) = upstream.accept().await.unwrap();
            let mut websocket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let _request = websocket.next().await.unwrap().unwrap();
            websocket
                .send(WebSocketMessage::Text(
                    json!({
                        "type":"response.completed",
                        "response":{"id":"resp-opaque","status":"completed","output":[output]}
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
            let WebSocketMessage::Text(text) =
                tokio::time::timeout(Duration::from_secs(5), websocket.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap()
            else {
                panic!("expected continuation on the original upstream socket");
            };
            let continuation: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(continuation["previous_response_id"], "resp-opaque");
            assert_eq!(continuation["input"], "next task");
            websocket
                .send(WebSocketMessage::Text(
                    json!({"type":"response.completed","response":{
                        "id":"resp-continued","status":"completed","output":[]
                    }})
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
            let (mut http, _) = tokio::time::timeout(Duration::from_secs(5), upstream.accept())
                .await
                .unwrap()
                .unwrap();
            let request = read_http_request(&mut http).await.unwrap();
            assert_eq!(request.method, "POST");
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let event = json!({"type":"response.completed","response":{
                "id":"resp-http","status":"completed","output":[]
            }});
            write_static_response(
                &mut http,
                "text/event-stream",
                format!("data: {event}\n\n").as_bytes(),
            )
            .await
            .unwrap();
            body
        });
        let (mut config, provider, model) = router_config(format!("http://{address}/v1"));
        config.profiles[0].supports_websockets = true;
        let router = LocalRouter::start(&config).await.unwrap();
        let mut snapshot = RouterSnapshot::from_config(&config);
        let route = Arc::make_mut(snapshot.routes.get_mut(&provider).unwrap());
        route.official_account = true;
        route.official_auth = Some(OfficialRouteAuth {
            account_id: "test-account".into(),
            email: None,
            record_path: auth_path.clone(),
            path: auth_path,
            siwc_path: None,
            accepts_incoming_authorization: false,
        });
        *router.snapshot.write().unwrap() = Arc::new(snapshot);
        let headers = [("session-id", "opaque-continuation")];
        let mut client = connect_router_websocket_with_headers(&router.endpoint(), &headers).await;
        let alias = model_alias(&provider, &model);
        let first = send_router_websocket_request(&mut client, &alias, "first task").await;
        assert_eq!(first.last().unwrap()["response"]["id"], "resp-opaque");
        for (previous, input, response) in [
            ("resp-opaque", "next task", "resp-continued"),
            ("resp-continued", "after reconnect", "resp-http"),
        ] {
            client
                .send(WebSocketMessage::Text(
                    json!({
                        "type":"response.create", "model":alias,
                        "previous_response_id":previous, "input":input
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
            let message = tokio::time::timeout(Duration::from_secs(5), client.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let WebSocketMessage::Text(text) = message else {
                panic!("expected terminal event");
            };
            let event: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(event["type"], "response.completed", "{event}");
            assert_eq!(event["response"]["id"], response, "{event}");
            if response == "resp-continued" {
                client.close(None).await.unwrap();
                client = connect_router_websocket_with_headers(&router.endpoint(), &headers).await;
            }
        }
        let body = upstream_task.await.unwrap();
        assert!(body.get("previous_response_id").is_none());
        assert_eq!(
            body["input"],
            json!([
                {"role":"user","content":"first task"}, expected_output,
                {"role":"user","content":"next task"},
                {"role":"user","content":"after reconnect"}
            ])
        );
        client.close(None).await.unwrap();
        router.stop().await.unwrap();
    }
}

#[tokio::test]
async fn official_prewarm_generate_false_is_answered_locally_on_http_fallback() {
    let auth_home = tempfile::tempdir().unwrap();
    let auth_path = auth_home.path().join("auth.json");
    std::fs::write(
        &auth_path,
        r#"{"auth_mode":"chatgpt","tokens":{"access_token":"test-access","account_id":"test-account"}}"#,
    )
    .unwrap();
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = upstream.local_addr().unwrap();
    let http_requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = http_requests.clone();
    let upstream_task = tokio::spawn(async move {
        let (stream, _) = upstream.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let _request = websocket.next().await.unwrap().unwrap();
        websocket
            .send(WebSocketMessage::Text(
                json!({
                    "type":"response.completed",
                    "response":{"id":"resp-opaque","status":"completed","output":[
                        {"type":"compaction","encrypted_content":"encrypted-compaction"}
                    ]}
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
        loop {
            let (mut http, _) = upstream.accept().await.unwrap();
            let request = read_http_request(&mut http).await.unwrap();
            recorded
                .lock()
                .unwrap()
                .push(serde_json::from_slice::<Value>(&request.body).unwrap());
            let event = json!({"type":"response.completed","response":{
                "id":"resp-http","status":"completed","output":[]
            }});
            write_static_response(
                &mut http,
                "text/event-stream",
                format!("data: {event}\n\n").as_bytes(),
            )
            .await
            .unwrap();
        }
    });
    let (mut config, provider, model) = router_config(format!("http://{address}/v1"));
    config.profiles[0].supports_websockets = true;
    let router = LocalRouter::start(&config).await.unwrap();
    let mut snapshot = RouterSnapshot::from_config(&config);
    let route = Arc::make_mut(snapshot.routes.get_mut(&provider).unwrap());
    route.official_account = true;
    route.official_auth = Some(OfficialRouteAuth {
        account_id: "test-account".into(),
        email: None,
        record_path: auth_path.clone(),
        path: auth_path,
        siwc_path: None,
        accepts_incoming_authorization: false,
    });
    *router.snapshot.write().unwrap() = Arc::new(snapshot);
    let mut client = connect_router_websocket_with_headers(
        &router.endpoint(),
        &[("session-id", "prewarm-http-fallback")],
    )
    .await;
    let alias = model_alias(&provider, &model);
    let first = send_router_websocket_request(&mut client, &alias, "first task").await;
    assert_eq!(first.last().unwrap()["response"]["id"], "resp-opaque");
    // 断开原连接后，含压缩项的完整历史仍通过 HTTP 恢复。
    client.close(None).await.unwrap();
    client = connect_router_websocket_with_headers(
        &router.endpoint(),
        &[("session-id", "prewarm-http-fallback")],
    )
    .await;
    client
        .send(WebSocketMessage::Text(
            json!({
                "type":"response.create",
                "model":alias,
                "generate":false,
                "previous_response_id":"resp-opaque",
                "input":"prewarm context"
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let prewarm = loop {
        let message = tokio::time::timeout(Duration::from_secs(5), client.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let WebSocketMessage::Text(text) = message {
            let event: Value = serde_json::from_str(text.as_str()).unwrap();
            if responses_event_is_terminal(&event) {
                break event;
            }
        }
    };
    assert_eq!(prewarm["type"], "response.completed", "{prewarm}");
    let prewarm_id = prewarm["response"]["id"].as_str().unwrap().to_string();
    assert!(prewarm_id.starts_with("resp_"), "{prewarm}");
    assert_eq!(prewarm["response"]["status"], "completed");
    assert_eq!(prewarm["response"]["output"], json!([]));
    client
        .send(WebSocketMessage::Text(
            json!({
                "type":"response.create",
                "model":alias,
                "previous_response_id":prewarm_id,
                "input":"real task"
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let turn = loop {
        let message = tokio::time::timeout(Duration::from_secs(5), client.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let WebSocketMessage::Text(text) = message {
            let event: Value = serde_json::from_str(text.as_str()).unwrap();
            if responses_event_is_terminal(&event) {
                break event;
            }
        }
    };
    assert_eq!(turn["response"]["id"], "resp-http", "{turn}");
    client.close(None).await.unwrap();
    router.stop().await.unwrap();
    upstream_task.abort();
    let http_requests = http_requests.lock().unwrap().clone();
    assert_eq!(http_requests.len(), 1, "{http_requests:?}");
    let body = &http_requests[0];
    assert!(body.get("generate").is_none());
    assert!(body.get("previous_response_id").is_none());
    assert_eq!(
        body["input"],
        json!([
            {"role":"user","content":"first task"},
            {"type":"compaction","encrypted_content":"encrypted-compaction"},
            {"role":"user","content":"prewarm context"},
            {"role":"user","content":"real task"}
        ])
    );
}

#[tokio::test]
async fn missing_codey_history_requests_full_input_before_sending_upstream() {
    for protocol in [
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS,
        crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES,
        // 原生线路续接旧适配线路的合成响应。
        crate::config::UPSTREAM_PROTOCOL_OPENAI_RESPONSES,
    ] {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let (mut config, provider, model) =
            router_config(format!("http://{}/v1", listener.local_addr().unwrap()));
        config.profiles[0].upstream_protocol = protocol.into();
        let router = LocalRouter::start(&config).await.unwrap();
        let mut client = connect_router_websocket(&router.endpoint()).await;
        client
            .send(WebSocketMessage::Text(
                json!({
                    "type":"response.create", "model":model_alias(&provider, &model),
                    "previous_response_id":"resp_codey_missing", "input":"next"
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
        let WebSocketMessage::Text(text) =
            tokio::time::timeout(Duration::from_secs(5), client.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
        else {
            panic!("expected recovery error");
        };
        let event: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(event["type"], "error", "{protocol}: {event}");
        assert_eq!(event["error"]["code"], "previous_response_not_found");
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err()
        );
        client.close(None).await.unwrap();
        router.stop().await.unwrap();
    }
}

#[tokio::test]
async fn previous_response_not_found_allows_client_full_request_retry() {
    for sse_wrapped in [false, true] {
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = upstream.local_addr().unwrap();
        let (no_replay_tx, no_replay_rx) = tokio::sync::oneshot::channel();
        let upstream_task = tokio::spawn(async move {
            let (stream, _) = upstream.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let _first = socket.next().await.unwrap().unwrap();
            socket
                .send(WebSocketMessage::Text(
                    json!({
                        "type":"response.completed",
                        "response":{"id":"resp-first","status":"completed","output":[]}
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();

            let WebSocketMessage::Text(text) = socket.next().await.unwrap().unwrap() else {
                panic!("expected continuation");
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(request["previous_response_id"], "resp-first");
            let error = json!({"type":"error","status":400,"error":{
                "type":"invalid_request_error","code":"previous_response_not_found",
                "message":"Previous response was not found. Retrying the full request."
            }});
            let frame = if sse_wrapped {
                format!("data: {error}\n\n")
            } else {
                error.to_string()
            };
            socket
                .send(WebSocketMessage::Text(frame.into()))
                .await
                .unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(150), upstream.accept())
                    .await
                    .is_err()
            );
            no_replay_tx.send(()).unwrap();

            let (stream, _) = tokio::time::timeout(Duration::from_secs(5), upstream.accept())
                .await
                .unwrap()
                .unwrap();
            let mut retry_socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let WebSocketMessage::Text(text) = retry_socket.next().await.unwrap().unwrap() else {
                panic!("expected full request retry");
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            assert!(request.get("previous_response_id").is_none());
            assert_eq!(
                request["input"],
                json!([
                    {"role":"user","content":"first"}, {"role":"user","content":"next"}
                ])
            );
            retry_socket
                .send(WebSocketMessage::Text(
                    json!({
                        "type":"response.completed",
                        "response":{"id":"resp-retry","status":"completed","output":[]}
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
        });
        let (mut config, provider, model) = router_config(format!("http://{address}/v1"));
        config.profiles[0].supports_websockets = true;
        let router = LocalRouter::start(&config).await.unwrap();
        let mut client = connect_router_websocket(&router.endpoint()).await;
        let alias = model_alias(&provider, &model);
        let first = send_router_websocket_request(&mut client, &alias, "first").await;
        assert_eq!(first.last().unwrap()["response"]["id"], "resp-first");
        client
            .send(WebSocketMessage::Text(
                json!({
                    "type":"response.create", "model":alias,
                    "previous_response_id":"resp-first", "input":"next"
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
        let WebSocketMessage::Text(text) =
            tokio::time::timeout(Duration::from_secs(5), client.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
        else {
            panic!("expected recovery error");
        };
        let event: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(event["type"], "error", "{event}");
        assert_eq!(event["error"]["code"], "previous_response_not_found");
        assert_eq!(event["error"]["type"], "invalid_request_error");
        assert!(
            event["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Responses WebSocket")
        );
        no_replay_rx.await.unwrap();
        client.close(None).await.unwrap();
        client = connect_router_websocket(&router.endpoint()).await;

        client
            .send(WebSocketMessage::Text(
                json!({
                    "type":"response.create", "model":alias, "input":[
                        {"role":"user","content":"first"}, {"role":"user","content":"next"}
                    ]
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
        let WebSocketMessage::Text(text) =
            tokio::time::timeout(Duration::from_secs(5), client.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
        else {
            panic!("expected successful retry");
        };
        let event: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(event["type"], "response.completed", "{event}");
        assert_eq!(event["response"]["id"], "resp-retry");
        upstream_task.await.unwrap();
        client.close(None).await.unwrap();
        router.stop().await.unwrap();
    }
}

#[tokio::test]
async fn persisted_context_rejection_without_previous_response_id_is_not_replayed() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (stream, _) = upstream.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let _request = websocket.next().await.unwrap().unwrap();
        websocket.send(WebSocketMessage::Text(json!({"type":"error","error":{
            "type":"invalid_request_error", "code":"unsupported_persisted_item_context",
            "message":"Persisted response contains hosted-tool, compaction, or unverifiable hidden reasoning state that Rustponses cannot replay."
        }}).to_string().into())).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(300), upstream.accept())
                .await
                .is_err()
        );
    });
    let (mut config, provider, model) = router_config(format!("http://{address}/v1"));
    config.profiles[0].supports_websockets = true;
    let router = LocalRouter::start(&config).await.unwrap();
    let mut client = connect_router_websocket(&router.endpoint()).await;
    let events =
        send_router_websocket_request(&mut client, &model_alias(&provider, &model), "task").await;
    let error = &events.last().unwrap()["response"]["error"];
    assert_eq!(
        error["codey"]["originalCode"],
        "unsupported_persisted_item_context"
    );
    upstream_task.await.unwrap();
    client.close(None).await.unwrap();
    router.stop().await.unwrap();
}

#[tokio::test]
async fn persisted_context_rejection_recovers_same_turn_over_http_with_complete_history() {
    for sse_wrapped in [false, true] {
        let logs = tempfile::tempdir().unwrap();
        let auth_home = tempfile::tempdir().unwrap();
        let auth_path = auth_home.path().join("auth.json");
        std::fs::write(
            &auth_path,
            r#"{"auth_mode":"chatgpt","tokens":{"access_token":"test-access","account_id":"test-account"}}"#,
        )
        .unwrap();
        let first_output = json!([
            {"type":"message","id":"msg-first","role":"assistant","status":"completed",
                "content":[{"type":"output_text","text":"first answer","annotations":[]}]},
            {"type":"reasoning","id":"rs-first","summary":[],"encrypted_content":"encrypted-reasoning"},
            {"type":"compaction","encrypted_content":"encrypted-compaction"}
        ]);
        let expected_output = first_output.clone();
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = upstream.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            let (stream, _) = upstream.accept().await.unwrap();
            let mut websocket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let _first = websocket.next().await.unwrap().unwrap();
            websocket
                .send(WebSocketMessage::Text(
                    json!({"type":"response.completed","response":{
                        "id":"resp-first","status":"completed","output":first_output
                    }})
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
            let WebSocketMessage::Text(text) =
                tokio::time::timeout(Duration::from_secs(5), websocket.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap()
            else {
                panic!("expected continuation on the original WebSocket");
            };
            let continuation: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(continuation["previous_response_id"], "resp-first");
            assert_eq!(continuation["input"], "next task");
            assert_eq!(continuation["type"], "response.create");
            assert!(continuation.get("stream").is_none());
            let error = json!({"type":"error","status":400,"error":{
                "type":"invalid_request_error","code":"unsupported_persisted_item_context",
                "message":"Persisted context cannot be replayed"
            }});
            websocket
                .send(WebSocketMessage::Text(
                    if sse_wrapped {
                        format!("data: {error}\n\n")
                    } else {
                        error.to_string()
                    }
                    .into(),
                ))
                .await
                .unwrap();
            let (mut http, _) = tokio::time::timeout(Duration::from_secs(5), upstream.accept())
                .await
                .expect("the rejected continuation must recover during the same client request")
                .unwrap();
            let request =
                tokio::time::timeout(Duration::from_secs(5), read_http_request(&mut http))
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(request.method, "POST");
            assert_eq!(request.path, "/v1/responses");
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let events = [
                json!({"type":"response.created","response":{"id":"resp-http","status":"in_progress"}}),
                json!({"type":"response.output_text.delta","response_id":"resp-http","delta":"recovered"}),
                json!({"type":"response.completed","response":{"id":"resp-http","status":"completed","output":[]}}),
            ];
            let response = events
                .iter()
                .map(|event| format!("data: {event}\n\n"))
                .collect::<String>();
            write_static_response(&mut http, "text/event-stream", response.as_bytes())
                .await
                .unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(300), upstream.accept())
                    .await
                    .is_err(),
                "one rejected continuation must produce only one HTTP recovery request"
            );
            body
        });
        let (mut config, provider, model) = router_config(format!("http://{address}/v1"));
        config.profiles[0].supports_websockets = true;
        config.route_request_log.enabled = true;
        config.route_request_log.backend = crate::config::RouteRequestLogBackend::Sqlite;
        let router = LocalRouter::start_with_logger(
            &config,
            Arc::new(RouteRequestLogController::with_root(
                logs.path().to_path_buf(),
            )),
        )
        .await
        .unwrap();
        let mut snapshot = RouterSnapshot::from_config(&config);
        let route = Arc::make_mut(snapshot.routes.get_mut(&provider).unwrap());
        route.official_account = true;
        route.official_auth = Some(OfficialRouteAuth {
            account_id: "test-account".into(),
            email: None,
            record_path: auth_path.clone(),
            path: auth_path,
            siwc_path: None,
            accepts_incoming_authorization: false,
        });
        *router.snapshot.write().unwrap() = Arc::new(snapshot);
        let mut client = connect_router_websocket(&router.endpoint()).await;
        let alias = model_alias(&provider, &model);
        let first = send_router_websocket_request(&mut client, &alias, "first task").await;
        assert_eq!(first.last().unwrap()["response"]["id"], "resp-first");
        client
            .send(WebSocketMessage::Text(
                json!({
                    "type":"response.create","model":alias,"previous_response_id":"resp-first",
                    "input":"next task","instructions":"keep this instruction","service_tier":"priority"
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
        let events = read_router_websocket_turn(&mut client).await;
        assert_eq!(
            events
                .iter()
                .map(|event| event["type"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "response.created",
                "response.output_text.delta",
                "response.completed"
            ],
            "the client must receive only the recovered HTTP turn: {events:?}"
        );
        assert_eq!(events[1]["delta"], "recovered");
        assert_eq!(events.last().unwrap()["response"]["id"], "resp-http");
        let body = tokio::time::timeout(Duration::from_secs(5), upstream_task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(body["model"], model);
        assert_eq!(body["stream"], true);
        assert_eq!(body["instructions"], "keep this instruction");
        assert_eq!(body["service_tier"], "priority");
        assert!(body.get("type").is_none());
        assert!(body.get("previous_response_id").is_none());
        let mut expected = vec![json!({"role":"user","content":"first task"})];
        expected.extend(expected_output.as_array().unwrap().iter().cloned());
        expected.push(json!({"role":"user","content":"next task"}));
        assert_eq!(body["input"], Value::Array(expected));
        client.close(None).await.unwrap();
        router.stop().await.unwrap();
        let page = crate::route_request_log::query_route_request_logs(
            logs.path(),
            crate::config::RouteRequestLogBackend::Sqlite,
            crate::route_request_log::RouteRequestLogQuery::default(),
        )
        .unwrap();
        assert_eq!(page.total, 2);
        let recovered = page
            .items
            .iter()
            .find(|item| item.fallback_count == 1)
            .unwrap();
        assert_eq!(recovered.status, "succeeded");
        assert!(recovered.error_code.is_none());
        assert_eq!(
            recovered.fallback_reason.as_deref(),
            Some("websocket_persisted_context_rejected")
        );
        assert_eq!(recovered.upstream_attempts.len(), 2);
        assert_eq!(
            recovered.upstream_attempts[0].transport,
            UpstreamTransport::WebSocket
        );
        assert_eq!(
            recovered.upstream_attempts[0].outcome,
            crate::route_request_log::AttemptOutcome::Failed
        );
        assert_eq!(
            recovered.upstream_attempts[1].transport,
            UpstreamTransport::HttpSse
        );
        assert_eq!(
            recovered.upstream_attempts[1].trigger,
            crate::route_request_log::AttemptTrigger::TransportFallback
        );
        assert_eq!(
            recovered.upstream_attempts[1].outcome,
            crate::route_request_log::AttemptOutcome::Succeeded
        );
    }
}

async fn assert_persisted_context_rejection_is_not_replayed(
    first_output: Option<Value>,
    continuation_input: Value,
    preceding_event: Option<Value>,
    error_type: &str,
    error_code: &str,
) {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = upstream.local_addr().unwrap();
    let mut first_response = json!({"type":"response.completed","response":{
        "id":"resp-first","status":"completed"
    }});
    if let Some(output) = first_output {
        first_response["response"]["output"] = output;
    }
    let error = json!({"type":"error","status":400,"error":{
        "type":error_type,"code":error_code,"message":"Persisted context cannot be replayed"
    }});
    let expected_preceding_event = preceding_event.clone();
    let upstream_task = tokio::spawn(async move {
        let (stream, _) = upstream.accept().await.unwrap();
        let mut websocket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let _first = websocket.next().await.unwrap().unwrap();
        websocket
            .send(WebSocketMessage::Text(first_response.to_string().into()))
            .await
            .unwrap();
        let WebSocketMessage::Text(text) =
            tokio::time::timeout(Duration::from_secs(5), websocket.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
        else {
            panic!("expected continuation on the original WebSocket");
        };
        let continuation: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(continuation["previous_response_id"], "resp-first");
        if let Some(event) = preceding_event {
            websocket
                .send(WebSocketMessage::Text(event.to_string().into()))
                .await
                .unwrap();
        }
        websocket
            .send(WebSocketMessage::Text(error.to_string().into()))
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(300), upstream.accept())
                .await
                .is_err(),
            "unsafe continuation must not start another upstream request"
        );
    });
    let (mut config, provider, model) = router_config(format!("http://{address}/v1"));
    config.profiles[0].supports_websockets = true;
    let router = LocalRouter::start(&config).await.unwrap();
    let mut client = connect_router_websocket(&router.endpoint()).await;
    let alias = model_alias(&provider, &model);
    let first = send_router_websocket_request(&mut client, &alias, "first task").await;
    assert_eq!(first.last().unwrap()["response"]["id"], "resp-first");
    client
        .send(WebSocketMessage::Text(
            json!({"type":"response.create","model":alias,
                "previous_response_id":"resp-first","input":continuation_input})
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let events = read_router_websocket_turn(&mut client).await;
    if let Some(event) = expected_preceding_event {
        assert_eq!(events.first().unwrap()["type"], event["type"]);
        assert_eq!(events.len(), 2, "{events:?}");
    } else {
        assert_eq!(events.len(), 1, "{events:?}");
    }
    assert_eq!(
        events.last().unwrap()["type"],
        "response.failed",
        "{events:?}"
    );
    let error = &events.last().unwrap()["response"]["error"];
    assert_eq!(error["codey"]["originalCode"], error_code, "{error}");
    tokio::time::timeout(Duration::from_secs(5), upstream_task)
        .await
        .unwrap()
        .unwrap();
    client.close(None).await.unwrap();
    router.stop().await.unwrap();
}

#[tokio::test]
async fn persisted_context_rejection_after_any_response_event_is_not_replayed() {
    for event in [
        json!({"type":"response.created","response":{"id":"resp-next","status":"in_progress"}}),
        json!({"type":"response.output_text.delta","response_id":"resp-next","delta":"started"}),
        json!({"type":"response.output_item.added","response_id":"resp-next","output_index":0,
            "item":{"type":"function_call","id":"fc-next","call_id":"call-next","name":"run","arguments":"{}"}}),
    ] {
        assert_persisted_context_rejection_is_not_replayed(
            Some(json!([])),
            json!("next task"),
            Some(event),
            "invalid_request_error",
            "unsupported_persisted_item_context",
        )
        .await;
    }
}

#[tokio::test]
async fn persisted_context_rejection_without_complete_replayable_history_is_not_replayed() {
    for (output, input) in [
        (None, json!("next task")),
        (
            Some(json!([{ "type":"item_reference","id":"unavailable-item" }])),
            json!("next task"),
        ),
        (
            Some(json!([])),
            json!([{ "type":"function_call_output","call_id":"unknown-call","output":"done" }]),
        ),
    ] {
        assert_persisted_context_rejection_is_not_replayed(
            output,
            input,
            None,
            "invalid_request_error",
            "unsupported_persisted_item_context",
        )
        .await;
    }
}

#[tokio::test]
async fn persisted_context_recovery_requires_exact_error_type_and_code() {
    for (error_type, error_code) in [
        ("server_error", "unsupported_persisted_item_context"),
        (
            "invalid_request_error",
            "unsupported_persisted_item_context_other",
        ),
    ] {
        assert_persisted_context_rejection_is_not_replayed(
            Some(json!([])),
            json!("next task"),
            None,
            error_type,
            error_code,
        )
        .await;
    }
}

#[tokio::test]
async fn websocket_service_tier_survives_forwarding_and_connection_reuse() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (stream, _) = upstream.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        for tier in ["priority", "default", "priority"] {
            let message = socket.next().await.unwrap().unwrap();
            let WebSocketMessage::Text(text) = message else {
                panic!("expected response.create text message");
            };
            let request: Value = serde_json::from_str(text.as_str()).unwrap();
            assert_eq!(request["type"], "response.create");
            assert_eq!(request["service_tier"], tier);
            socket
                .send(WebSocketMessage::Text(
                    json!({
                        "type":"response.completed",
                        "response":{
                            "id":format!("resp-{tier}"),
                            "status":"completed",
                            "service_tier":"default",
                            "output":[],
                        }
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
        }
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].supports_websockets = true;
    let router = LocalRouter::start(&config).await.unwrap();
    let mut socket = connect_router_websocket(&router.endpoint()).await;
    for tier in ["priority", "default", "priority"] {
        socket
            .send(WebSocketMessage::Text(
                json!({
                    "type":"response.create",
                    "model":model_alias(&provider_id, &model),
                    "input":"hello",
                    "service_tier":tier,
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let WebSocketMessage::Text(text) = message else {
            panic!("expected response.completed text message");
        };
        let event: Value = serde_json::from_str(text.as_str()).unwrap();
        assert_eq!(event["type"], "response.completed");
        assert_eq!(event["response"]["service_tier"], "default");
    }
    socket.close(None).await.unwrap();
    upstream_task.await.unwrap();
    router.stop().await.unwrap();
}

#[allow(clippy::result_large_err)]
#[tokio::test]
async fn subagents_use_isolated_upstream_websockets() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let mut requests = Vec::new();
        for sequence in 1..=2 {
            let (stream, _) = tokio::time::timeout(Duration::from_secs(1), upstream.accept())
                .await
                .expect("each subagent must open its own upstream WebSocket")
                .unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let WebSocketMessage::Text(text) = socket.next().await.unwrap().unwrap() else {
                panic!("expected subagent response.create text message");
            };
            let request = serde_json::from_str::<Value>(text.as_str()).unwrap();
            assert_eq!(request["type"], "response.create");
            assert!(request.get("stream").is_none());
            socket
                .send(WebSocketMessage::Text(
                    serde_json::to_string(&json!({
                        "type":"response.completed",
                        "response":{
                            "id":format!("resp-subagent-{sequence}"),
                            "object":"response",
                            "status":"completed",
                            "model":request["model"],
                            "output":[],
                        }
                    }))
                    .unwrap()
                    .into(),
                ))
                .await
                .unwrap();
            requests.push(request);
        }
        requests
    });

    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].supports_websockets = true;
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let alias = model_alias(&provider_id, &model);

    for (header, value, input) in [
        ("x-openai-subagent", "codey_worker", "first child"),
        ("x-codex-parent-thread-id", "parent-thread", "second child"),
    ] {
        let mut socket = connect_router_websocket_with_headers(&endpoint, &[(header, value)]).await;
        let events = send_router_websocket_request(&mut socket, &alias, input).await;
        assert_eq!(events.last().unwrap()["type"], "response.completed");
        socket.close(None).await.unwrap();
    }

    let requests = upstream_task.await.unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["input"], "first child");
    assert_eq!(requests[1]["input"], "second child");
    router.stop().await.unwrap();
}

#[allow(clippy::result_large_err)]
#[tokio::test]
async fn websocket_request_without_model_uses_configured_default() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (stream, _) = upstream.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let WebSocketMessage::Text(text) = socket.next().await.unwrap().unwrap() else {
            panic!("expected response.create text message");
        };
        let request = serde_json::from_str::<Value>(text.as_str()).unwrap();
        socket
            .send(WebSocketMessage::Text(
                serde_json::to_string(&json!({
                    "type":"response.completed",
                    "response":{
                        "id":"resp-default-model",
                        "object":"response",
                        "status":"completed",
                        "model":request["model"],
                        "output":[],
                    }
                }))
                .unwrap()
                .into(),
            ))
            .await
            .unwrap();
        request
    });

    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].supports_websockets = true;
    config.default_model = model_alias(&provider_id, &model);
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let mut socket = connect_router_websocket(&endpoint).await;
    socket
        .send(WebSocketMessage::Text(
            serde_json::to_string(&json!({
                "type":"response.create",
                "input":"resume without an explicit model",
            }))
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();

    let event = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let WebSocketMessage::Text(text) = event else {
        panic!("expected response.completed text message");
    };
    let event = serde_json::from_str::<Value>(text.as_str()).unwrap();
    assert_eq!(event["type"], "response.completed");

    socket.close(None).await.unwrap();
    let request = upstream_task.await.unwrap();
    assert_eq!(request["model"], model);
    assert_eq!(request["input"], "resume without an explicit model");
    router.stop().await.unwrap();
}

#[allow(clippy::result_large_err)]
#[tokio::test]
async fn upstream_websocket_reconnects_when_account_identity_changes() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let captured_accounts = Arc::new(Mutex::new(Vec::new()));
    let server_accounts = Arc::clone(&captured_accounts);
    let upstream_task = tokio::spawn(async move {
        let mut sockets = Vec::new();
        for sequence in 1..=2 {
            let (stream, _) = tokio::time::timeout(Duration::from_secs(1), upstream.accept())
                .await
                .expect("changed account identity must open a new upstream connection")
                .unwrap();
            let server_accounts = Arc::clone(&server_accounts);
            let mut socket = accept_hdr_async_with_config(
                stream,
                move |request: &WebSocketRequest, response: WebSocketResponse| {
                    server_accounts.lock().unwrap().push(
                        request
                            .headers()
                            .get(CHATGPT_ACCOUNT_ID_HEADER)
                            .and_then(|value| value.to_str().ok())
                            .unwrap_or_default()
                            .to_string(),
                    );
                    Ok(response)
                },
                None,
            )
            .await
            .unwrap();
            let message = socket.next().await.unwrap().unwrap();
            assert!(matches!(message, WebSocketMessage::Text(_)));
            socket
                .send(WebSocketMessage::Text(
                    serde_json::to_string(&json!({
                        "type":"response.completed",
                        "response":{
                            "id":format!("resp-{sequence}"),
                            "object":"response",
                            "status":"completed",
                            "output":[],
                        }
                    }))
                    .unwrap()
                    .into(),
                ))
                .await
                .unwrap();
            // Keep the first socket alive so the second handshake proves
            // that identity matching, rather than EOF detection, forced
            // the reconnect.
            sockets.push(socket);
        }
        server_accounts.lock().unwrap().clone()
    });

    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].supports_websockets = true;
    let snapshot = RouterSnapshot::from_config(&config);
    let route = Arc::clone(&snapshot.routes[&provider_id]);
    let (downstream_socket, mut downstream_peer) = local_websocket_pair().await;
    let mut downstream = WebSocketResponsesDownstream::new(downstream_socket);

    for (account_id, input) in [("acct-first", "first"), ("acct-second", "second")] {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer same-token"));
        headers.insert(
            HeaderName::from_static(CHATGPT_ACCOUNT_ID_HEADER),
            HeaderValue::from_str(account_id).unwrap(),
        );
        let mut body = json!({"model":model,"input":input});
        assert_eq!(
            downstream
                .proxy_upstream_websocket(&route, &headers, &mut body, false, None)
                .await
                .unwrap(),
            UpstreamWebSocketAttempt::Completed
        );
        let event = downstream_peer.next().await.unwrap().unwrap();
        assert!(matches!(event, WebSocketMessage::Text(_)));
    }

    assert_eq!(
        upstream_task.await.unwrap(),
        vec!["acct-first".to_string(), "acct-second".to_string()]
    );
}

#[allow(clippy::result_large_err)]
#[tokio::test]
async fn upstream_websocket_keeps_continuation_on_original_account_connection() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (stream, _) = upstream.accept().await.unwrap();
        let captured_account = Arc::new(Mutex::new(String::new()));
        let server_account = Arc::clone(&captured_account);
        let mut socket = accept_hdr_async_with_config(
            stream,
            move |request: &WebSocketRequest, response: WebSocketResponse| {
                *server_account.lock().unwrap() = request
                    .headers()
                    .get(CHATGPT_ACCOUNT_ID_HEADER)
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                Ok(response)
            },
            None,
        )
        .await
        .unwrap();

        let mut requests = Vec::new();
        for sequence in 1..=2 {
            let WebSocketMessage::Text(text) = socket.next().await.unwrap().unwrap() else {
                panic!("expected response.create text message");
            };
            let request = serde_json::from_str::<Value>(text.as_str()).unwrap();
            requests.push(request);
            socket
                .send(WebSocketMessage::Text(
                    serde_json::to_string(&json!({
                        "type":"response.completed",
                        "response":{
                            "id":format!("resp-{sequence}"),
                            "object":"response",
                            "status":"completed",
                            "output":[],
                        }
                    }))
                    .unwrap()
                    .into(),
                ))
                .await
                .unwrap();
        }

        let opened_replacement =
            tokio::time::timeout(Duration::from_millis(200), upstream.accept())
                .await
                .is_ok();
        (
            captured_account.lock().unwrap().clone(),
            requests,
            opened_replacement,
        )
    });

    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].supports_websockets = true;
    let snapshot = RouterSnapshot::from_config(&config);
    let route = Arc::clone(&snapshot.routes[&provider_id]);
    let (downstream_socket, mut downstream_peer) = local_websocket_pair().await;
    let mut downstream = WebSocketResponsesDownstream::new(downstream_socket);

    for (account_id, previous_response_id) in
        [("acct-first", None), ("acct-second", Some("resp-1"))]
    {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer same-token"));
        headers.insert(
            HeaderName::from_static(CHATGPT_ACCOUNT_ID_HEADER),
            HeaderValue::from_str(account_id).unwrap(),
        );
        let mut body = json!({"model":model,"input":account_id});
        if let Some(previous_response_id) = previous_response_id {
            body.as_object_mut().unwrap().insert(
                "previous_response_id".to_string(),
                Value::String(previous_response_id.to_string()),
            );
        }
        assert_eq!(
            downstream
                .proxy_upstream_websocket(&route, &headers, &mut body, false, None)
                .await
                .unwrap(),
            UpstreamWebSocketAttempt::Completed
        );
        let event = downstream_peer.next().await.unwrap().unwrap();
        assert!(matches!(event, WebSocketMessage::Text(_)));
    }

    let (captured_account, requests, opened_replacement) = upstream_task.await.unwrap();
    assert_eq!(captured_account, "acct-first");
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["previous_response_id"], "resp-1");
    assert!(!opened_replacement);
}

#[allow(clippy::result_large_err)]
#[tokio::test]
async fn unknown_previous_response_id_uses_http_fallback_instead_of_websocket_reuse() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (stream, _) = upstream.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let WebSocketMessage::Text(text) = socket.next().await.unwrap().unwrap() else {
            panic!("expected first response.create text message");
        };
        let first_request = serde_json::from_str::<Value>(text.as_str()).unwrap();
        socket
            .send(WebSocketMessage::Text(
                serde_json::to_string(&json!({
                    "type":"response.completed",
                    "response":{
                        "id":"resp-known-on-websocket",
                        "object":"response",
                        "status":"completed",
                        "output":[],
                    }
                }))
                .unwrap()
                .into(),
            ))
            .await
            .unwrap();

        let reused_existing_socket =
            tokio::time::timeout(Duration::from_millis(200), socket.next())
                .await
                .is_ok();
        let opened_replacement =
            tokio::time::timeout(Duration::from_millis(200), upstream.accept())
                .await
                .is_ok();
        (first_request, reused_existing_socket, opened_replacement)
    });

    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].supports_websockets = true;
    let snapshot = RouterSnapshot::from_config(&config);
    let route = Arc::clone(&snapshot.routes[&provider_id]);
    let (downstream_socket, mut downstream_peer) = local_websocket_pair().await;
    let mut downstream = WebSocketResponsesDownstream::new(downstream_socket);
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer same-token"));
    headers.insert(
        HeaderName::from_static(CHATGPT_ACCOUNT_ID_HEADER),
        HeaderValue::from_static("acct-same"),
    );

    let mut first_body = json!({"model":model,"input":"first"});
    assert_eq!(
        downstream
            .proxy_upstream_websocket(&route, &headers, &mut first_body, false, None)
            .await
            .unwrap(),
        UpstreamWebSocketAttempt::Completed
    );
    let event = downstream_peer.next().await.unwrap().unwrap();
    assert!(matches!(event, WebSocketMessage::Text(_)));

    let mut continuation_from_elsewhere = json!({
        "model":model,
        "input":"second",
        "previous_response_id":"resp-created-over-http"
    });
    assert_eq!(
        downstream
            .proxy_upstream_websocket(
                &route,
                &headers,
                &mut continuation_from_elsewhere,
                false,
                None,
            )
            .await
            .unwrap(),
        UpstreamWebSocketAttempt::UseHttp("websocket_history_unavailable")
    );

    let (first_request, reused_existing_socket, opened_replacement) = upstream_task.await.unwrap();
    assert_eq!(first_request["input"], "first");
    assert!(!reused_existing_socket);
    assert!(!opened_replacement);
}

#[tokio::test]
async fn local_responses_websocket_rejects_missing_router_token() {
    let (config, _, _) = router_config("http://127.0.0.1:9/v1".into());
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let url = format!(
        "{}/responses",
        endpoint.base_url.replacen("http://", "ws://", 1)
    );

    let error = connect_async_with_config(url, None, false)
        .await
        .unwrap_err();
    let tokio_tungstenite::tungstenite::Error::Http(response) = error else {
        panic!("expected HTTP handshake rejection");
    };
    assert_eq!(response.status(), WebSocketStatusCode::UNAUTHORIZED);
    router.stop().await.unwrap();
}

#[tokio::test]
async fn task_activity_is_readable_without_the_router_token() {
    let (config, _, _) = router_config("http://127.0.0.1:9/v1".into());
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let url = reqwest::Url::parse(&endpoint.base_url).unwrap();
    let mut stream = TcpStream::connect((url.host_str().unwrap(), url.port().unwrap()))
        .await
        .unwrap();
    let body = r#"{"schema":"codey.appserver.v1","call":"codey://getTasks"}"#;
    stream
        .write_all(
            format!(
                "POST /codey/api/appserver HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut rejected = String::new();
    tokio::time::timeout(Duration::from_secs(2), stream.read_to_string(&mut rejected))
        .await
        .expect("task counts should reject an anonymous request")
        .unwrap();
    assert!(rejected.starts_with("HTTP/1.1 401 "), "{rejected}");
    assert!(rejected.contains("invalid_router_token"), "{rejected}");

    let mut stream = TcpStream::connect((url.host_str().unwrap(), url.port().unwrap()))
        .await
        .unwrap();
    stream
        .write_all(
            format!(
                "POST /codey/api/appserver HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                endpoint.token,
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = String::new();
    tokio::time::timeout(
        Duration::from_secs(15),
        stream.read_to_string(&mut response),
    )
    .await
    .expect("task counts should respond")
    .unwrap();
    assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
    assert!(
        response.contains("\"schema\":\"codey.appserver.v1\""),
        "{response}"
    );
    assert!(response.contains("\"running\""), "{response}");
    assert!(response.contains("\"failed\""), "{response}");
    assert!(!response.contains(&endpoint.token), "{response}");
    router.stop().await.unwrap();
}

#[tokio::test]
async fn app_server_call_rejects_an_invalid_method_without_the_router_token() {
    let (config, _, _) = router_config("http://127.0.0.1:9/v1".into());
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let url = reqwest::Url::parse(&endpoint.base_url).unwrap();
    let mut stream = TcpStream::connect((url.host_str().unwrap(), url.port().unwrap()))
        .await
        .unwrap();
    stream
        .write_all(
            b"POST /codey/api/appserver HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        )
        .await
        .unwrap();
    let mut rejected = String::new();
    tokio::time::timeout(Duration::from_secs(2), stream.read_to_string(&mut rejected))
        .await
        .expect("anonymous app-server call should be rejected")
        .unwrap();
    assert!(rejected.starts_with("HTTP/1.1 401 "), "{rejected}");
    assert!(rejected.contains("invalid_router_token"), "{rejected}");

    let mut stream = TcpStream::connect((url.host_str().unwrap(), url.port().unwrap()))
        .await
        .unwrap();
    stream
        .write_all(
            format!(
                "POST /codey/api/appserver HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
                endpoint.token
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = String::new();
    tokio::time::timeout(Duration::from_secs(2), stream.read_to_string(&mut response))
        .await
        .expect("invalid app-server call should respond")
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 400 "), "{response}");
    assert!(response.contains("\"error\""), "{response}");
    assert!(!response.contains(&endpoint.token), "{response}");

    let method =
        r#"{"schema":"codey.appserver.v1","call":"codey://appServer/thread/list","params":{}}"#;
    let mut stream = TcpStream::connect((url.host_str().unwrap(), url.port().unwrap()))
        .await
        .unwrap();
    stream
        .write_all(
            format!(
                "POST /codey/api/appserver HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{method}",
                endpoint.token,
                method.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = String::new();
    tokio::time::timeout(Duration::from_secs(2), stream.read_to_string(&mut response))
        .await
        .expect("unlisted app-server method should be rejected")
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 400 "), "{response}");
    assert!(response.contains("\"error\""), "{response}");
    assert!(!response.contains(&endpoint.token), "{response}");
    router.stop().await.unwrap();
}

#[tokio::test]
async fn idle_connection_receives_a_request_timeout_without_a_router_failure() {
    let (config, _, _) = router_config("http://127.0.0.1:9/v1".into());
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let url = reqwest::Url::parse(&endpoint.base_url).unwrap();
    let mut stream = TcpStream::connect((url.host_str().unwrap(), url.port().unwrap()))
        .await
        .unwrap();

    // 连接后不发请求：探测超时按请求超时收尾，不能变成路由失败事件。
    let mut response = String::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_string(&mut response))
        .await
        .expect("空闲连接应在探测限期内收到超时响应")
        .unwrap();
    assert!(
        response.starts_with("HTTP/1.1 408 Request Timeout\r\n"),
        "{response}"
    );
    assert!(response.contains("request_timeout"), "{response}");
    router.stop().await.unwrap();
}

#[tokio::test]
async fn idle_downstream_websockets_do_not_consume_connection_permits() {
    let (config, _, _) = router_config("http://127.0.0.1:9/v1".into());
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let mut sockets = Vec::new();
    for _ in 0..MAX_CONCURRENT_CONNECTIONS {
        sockets.push(connect_router_websocket(&endpoint).await);
    }
    let url = reqwest::Url::parse(&endpoint.base_url).unwrap();
    let mut last = String::new();
    let mut available = false;
    for _ in 0..50 {
        let mut health = TcpStream::connect((url.host_str().unwrap(), url.port().unwrap()))
            .await
            .unwrap();
        health
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        last.clear();
        tokio::time::timeout(Duration::from_secs(2), health.read_to_string(&mut last))
            .await
            .expect("healthz should respond")
            .unwrap();
        if last.contains("200") && last.contains("ok") {
            available = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        available,
        "idle websockets should leave a connection slot for healthz, got {last}"
    );
    drop(sockets);
    router.stop().await.unwrap();
}

#[tokio::test]
async fn total_admitted_connection_budget_still_reports_router_busy() {
    let (config, _, _) = router_config("http://127.0.0.1:9/v1".into());
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let url = reqwest::Url::parse(&endpoint.base_url).unwrap();
    let mut silent = Vec::new();
    let head = format!(
        "POST /v1/responses HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\nContent-Length: 100\r\n\r\n",
        endpoint.token
    );
    for _ in 0..MAX_ADMITTED_CONNECTIONS {
        let mut stream = TcpStream::connect((url.host_str().unwrap(), url.port().unwrap()))
            .await
            .unwrap();
        stream.write_all(head.as_bytes()).await.unwrap();
        silent.push(stream);
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut last = String::new();
    let mut busy = false;
    for _ in 0..20 {
        let mut health = TcpStream::connect((url.host_str().unwrap(), url.port().unwrap()))
            .await
            .unwrap();
        if health
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .is_err()
        {
            busy = true;
            break;
        }
        last.clear();
        match tokio::time::timeout(Duration::from_secs(2), health.read_to_string(&mut last)).await {
            Ok(Ok(_)) if last.contains("router_busy") => {
                busy = true;
                break;
            }
            Ok(Err(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::UnexpectedEof
                ) =>
            {
                // 拒绝名额也用尽时，这条连接会被直接丢掉。
                busy = true;
                break;
            }
            Ok(Ok(_)) | Ok(Err(_)) => {}
            Err(_) => break,
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        busy,
        "in-flight connections should still saturate the router, got {last}"
    );
    drop(silent);
    router.stop().await.unwrap();
}

#[tokio::test]
async fn unsupported_websocket_handshake_falls_back_to_http_until_config_changes() {
    let logs = tempfile::tempdir().unwrap();
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut handshake_stream, _) = upstream.accept().await.unwrap();
        let mut handshake_bytes = Vec::new();
        let mut chunk = [0_u8; 2048];
        loop {
            let read = handshake_stream.read(&mut chunk).await.unwrap();
            assert!(read > 0);
            handshake_bytes.extend_from_slice(&chunk[..read]);
            if find_header_end(&handshake_bytes).is_some() {
                break;
            }
        }
        handshake_stream
            .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
            .await
            .unwrap();
        drop(handshake_stream);

        let mut requests = Vec::new();
        for sequence in 1..=2 {
            let (mut stream, _) = upstream.accept().await.unwrap();
            let request = read_http_request(&mut stream).await.unwrap();
            let request_body = serde_json::from_slice::<Value>(&request.body).unwrap();
            let response = json!({
                "id":format!("resp-http-{sequence}"),
                "object":"response",
                "status":"completed",
                "model":request_body["model"],
                "output":[],
            })
            .to_string();
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{response}",
                        response.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            requests.push((request.method, request.path, request_body));
        }
        (String::from_utf8(handshake_bytes).unwrap(), requests)
    });

    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].supports_websockets = true;
    config.route_request_log.enabled = true;
    config.route_request_log.backend = crate::config::RouteRequestLogBackend::Sqlite;
    let router = LocalRouter::start_with_logger(
        &config,
        Arc::new(RouteRequestLogController::with_root(
            logs.path().to_path_buf(),
        )),
    )
    .await
    .unwrap();
    let endpoint = router.endpoint();
    let alias = model_alias(&provider_id, &model);
    let mut socket = connect_router_websocket(&endpoint).await;

    let first =
        send_router_websocket_request_on_stream(&mut socket, &alias, "first", Some("main")).await;
    assert!(
        router
            .websocket_backoffs
            .lock()
            .unwrap()
            .entries
            .values()
            .any(|backoff| backoff.unsupported),
        "404 handshake should suppress WebSocket retries until the capability TTL expires"
    );
    socket.close(None).await.unwrap();
    let mut second_socket = connect_router_websocket(&endpoint).await;
    let second = send_router_websocket_request(&mut second_socket, &alias, "second").await;
    assert_eq!(first.last().unwrap()["type"], "response.completed");
    assert_eq!(second.last().unwrap()["type"], "response.completed");
    assert!(first.iter().all(|event| event["stream_id"] == "main"));
    assert!(second.iter().all(|event| event.get("stream_id").is_none()));

    second_socket.close(None).await.unwrap();
    let (handshake, requests) = upstream_task.await.unwrap();
    assert!(handshake.starts_with("GET /v1/responses HTTP/1.1\r\n"));
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|request| request.0 == "POST"));
    assert!(requests.iter().all(|request| request.1 == "/v1/responses"));
    assert_eq!(requests[0].2["model"], model);
    assert_eq!(requests[0].2["stream"], true);
    assert!(requests[0].2.get("stream_id").is_none());
    router.stop().await.unwrap();
    let page = crate::route_request_log::query_route_request_logs(
        logs.path(),
        crate::config::RouteRequestLogBackend::Sqlite,
        crate::route_request_log::RouteRequestLogQuery::default(),
    )
    .unwrap();
    assert_eq!(page.total, 2);
    assert!(page.items.iter().all(|item| item.fallback_count == 1));
    for item in &page.items {
        assert_eq!(
            item.upstream_attempts.len(),
            1,
            "握手和负能力缓存不计入模型请求次数"
        );
        let attempt = &item.upstream_attempts[0];
        assert_eq!(attempt.transport, UpstreamTransport::HttpSse);
        assert_eq!(
            attempt.trigger,
            crate::route_request_log::AttemptTrigger::TransportFallback
        );
        assert_eq!(
            attempt.outcome,
            crate::route_request_log::AttemptOutcome::Succeeded
        );
    }
    let mut reasons: Vec<_> = page
        .items
        .iter()
        .map(|item| item.fallback_reason.as_deref())
        .collect();
    reasons.sort();
    assert_eq!(
        reasons,
        vec![
            Some("websocket_backoff"),
            Some("websocket_endpoint_unsupported")
        ]
    );
}

#[tokio::test]
async fn websocket_entry_reports_http_only_route_failures_as_http() {
    for (status, content_type, body, code, detail) in [
        (
            "200 OK",
            "text/event-stream",
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-cut\"}}\n\n",
            "upstream_response_failed",
            "终态事件前断开",
        ),
        (
            "503 Service Unavailable",
            "application/json",
            "{\"error\":{\"message\":\"auth_unavailable: no auth available\"}}",
            "upstream_http_error",
            "auth_unavailable",
        ),
    ] {
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = upstream.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            let (mut stream, _) = upstream.accept().await.unwrap();
            let request = read_http_request(&mut stream).await.unwrap();
            assert_eq!(request.method, "POST");
            assert_eq!(request.path, "/v1/responses");
            assert_eq!(
                serde_json::from_slice::<Value>(&request.body).unwrap()["stream"],
                true
            );
            stream.write_all(format!(
                "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len(),
            ).as_bytes()).await.unwrap();
        });
        let (mut config, provider_id, model) = router_config(format!("http://{address}/v1"));
        config.profiles[0].supports_websockets = false;
        let router = LocalRouter::start(&config).await.unwrap();
        let mut socket = connect_router_websocket(&router.endpoint()).await;
        let events =
            send_router_websocket_request(&mut socket, &model_alias(&provider_id, &model), "hello")
                .await;
        let error = &events.last().unwrap()["response"]["error"];
        assert_eq!(events.last().unwrap()["type"], "response.failed");
        assert_eq!(error["code"], code);
        let message = error["message"].as_str().unwrap();
        assert!(message.contains(detail), "{message}");
        assert!(!message.contains("WebSocket"), "{message}");
        assert_eq!(error["codey"]["routeId"], provider_id);
        upstream_task.await.unwrap();
        socket.close(None).await.unwrap();
        router.stop().await.unwrap();
    }
}

#[tokio::test]
async fn websocket_disconnect_after_response_create_is_not_replayed_over_http() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (stream, _) = upstream.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let message = socket.next().await.unwrap().unwrap();
        let WebSocketMessage::Text(text) = message else {
            panic!("expected response.create text message");
        };
        let request = serde_json::from_str::<Value>(text.as_str()).unwrap();
        socket.close(None).await.unwrap();
        let replayed = tokio::time::timeout(Duration::from_millis(500), upstream.accept())
            .await
            .is_ok();
        (request, replayed)
    });

    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].supports_websockets = true;
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let alias = model_alias(&provider_id, &model);
    let mut socket = connect_router_websocket(&endpoint).await;

    let events = send_router_websocket_request(&mut socket, &alias, "side effect").await;
    assert_eq!(events.last().unwrap()["type"], "response.failed");
    assert_eq!(
        events.last().unwrap()["response"]["error"]["code"],
        "websocket_proxy_failed"
    );

    let (request, replayed) = upstream_task.await.unwrap();
    assert_eq!(request["type"], "response.create");
    assert!(
        !replayed,
        "committed WebSocket request must not be replayed"
    );
    socket.close(None).await.unwrap();
    router.stop().await.unwrap();
}

#[tokio::test]
async fn request_body_budget_rejects_before_allocating_the_declared_body() {
    let (mut reader, mut writer) = tokio::io::duplex(4096);
    writer
        .write_all(
            b"POST /v1/responses HTTP/1.1\r\ncontent-length: 131072\r\nconnection: close\r\n\r\n",
        )
        .await
        .unwrap();
    let budget = Arc::new(Semaphore::new(1));

    let error = read_http_request_with_budget(&mut reader, Some(&budget))
        .await
        .unwrap_err();

    assert!(
        error
            .downcast_ref::<RequestBodyBudgetUnavailable>()
            .is_some()
    );
    assert_eq!(budget.available_permits(), 1);
}

#[tokio::test]
async fn request_budget_accounts_for_json_and_conversion_working_memory() {
    let (mut reader, mut writer) = tokio::io::duplex(4096);
    writer
        .write_all(
            b"POST /v1/responses HTTP/1.1\r\ncontent-length: 65536\r\nconnection: close\r\n\r\n",
        )
        .await
        .unwrap();
    let budget = Arc::new(Semaphore::new(REQUEST_MEMORY_BUDGET_MULTIPLIER - 1));

    let error = read_http_request_with_budget(&mut reader, Some(&budget))
        .await
        .unwrap_err();

    assert!(
        error
            .downcast_ref::<RequestBodyBudgetUnavailable>()
            .is_some()
    );
    assert_eq!(
        budget.available_permits(),
        REQUEST_MEMORY_BUDGET_MULTIPLIER - 1
    );
}

#[tokio::test]
async fn zstd_compressed_responses_request_is_decoded_and_forwarded_as_json() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let content_encoding =
            incoming_header(&request, CONTENT_ENCODING.as_str()).map(str::to_string);
        let content_types = request
            .headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(CONTENT_TYPE.as_str()))
            .map(|(_, value)| value.clone())
            .collect::<Vec<_>>();
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        write_json_response(
            &mut stream,
            200,
            &json!({
                "id":"resp-zstd",
                "object":"response",
                "status":"completed",
                "model":body["model"],
                "output":[],
            }),
        )
        .await
        .unwrap();
        (content_encoding, content_types, body)
    });
    let (config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let request_body = serde_json::to_vec(&json!({
        "model":model_alias(&provider_id, &model),
        "input":[{
            "role":"user",
            "content":[{"type":"input_text","text":"compressed"}],
        }],
        "store":false,
        "stream":false,
    }))
    .unwrap();
    let compressed = zstd::stream::encode_all(Cursor::new(request_body), 3).unwrap();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .header(CONTENT_TYPE, "application/json")
        .header(CONTENT_ENCODING, "zstd")
        .body(compressed)
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(response.json::<Value>().await.unwrap()["id"], "resp-zstd");
    let (content_encoding, content_types, body) = upstream_task.await.unwrap();
    assert!(content_encoding.is_none());
    assert_eq!(content_types, ["application/json"]);
    assert_eq!(body["model"], model);
    assert_eq!(body["input"][0]["content"][0]["text"], "compressed");
    router.stop().await.unwrap();
}

#[tokio::test]
async fn native_route_retries_once_with_a_reasoning_text_placeholder() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let mut attempts = Vec::new();
        'connections: loop {
            let Ok((mut stream, _)) = upstream.accept().await else {
                break;
            };
            loop {
                let Ok(request) = read_http_request(&mut stream).await else {
                    continue 'connections;
                };
                let body = serde_json::from_slice::<Value>(&request.body).unwrap();
                attempts.push(body.clone());
                if attempts.len() == 1 {
                    write_json_response(
                        &mut stream,
                        400,
                        &json!({
                            "error": {
                                "message": "Upstream request failed: [invalid_request_error] \
                                    The `reasoning_text` in the thinking mode must be passed back to the API.",
                                "type": "invalid_request_error",
                                "code": "invalid_request_error",
                            }
                        }),
                    )
                    .await
                    .unwrap();
                } else {
                    write_json_response(
                        &mut stream,
                        200,
                        &json!({
                            "id":"resp-reasoning-retry",
                            "object":"response",
                            "status":"completed",
                            "model":body["model"],
                            "output":[],
                        }),
                    )
                    .await
                    .unwrap();
                    break 'connections;
                }
            }
        }
        attempts
    });
    let (config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model":model_alias(&provider_id, &model),
            "input":[
                {
                    "type":"reasoning",
                    "id":"rs_provider",
                    "summary":[],
                    "encrypted_content":"opaque-state",
                },
                {"role":"user","content":[{"type":"input_text","text":"继续"}]},
            ],
            "store":false,
            "stream":false,
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.json::<Value>().await.unwrap()["id"],
        "resp-reasoning-retry"
    );
    let attempts = upstream_task.await.unwrap();
    assert_eq!(attempts.len(), 2);
    assert!(attempts[0]["input"][0].get("content").is_none());
    assert_eq!(
        attempts[1]["input"][0]["content"],
        json!([{"type":"reasoning_text","text":"(thinking unavailable)"}])
    );
    assert_eq!(attempts[0]["input"][1], attempts[1]["input"][1]);
    router.stop().await.unwrap();
}

#[tokio::test]
async fn reasoning_content_missing_replays_a_placeholder_for_the_previous_turn() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let mut attempts = Vec::new();
        'connections: loop {
            let Ok((mut stream, _)) = upstream.accept().await else {
                break;
            };
            loop {
                let Ok(request) = read_http_request(&mut stream).await else {
                    continue 'connections;
                };
                let body = serde_json::from_slice::<Value>(&request.body).unwrap();
                attempts.push(body.clone());
                if attempts.len() == 1 {
                    write_json_response(
                        &mut stream,
                        400,
                        &json!({
                            "error": {
                                "message": "{\"code\":11155,\"msg\":\"the reasoning content from the previous turn must be passed back in thinking mode\",\"extError\":{\"code\":\"reasoning_content_missing\",\"message\":\"the reasoning content from the previous turn must be passed back in thinking mode\",\"type\":\"invalid_request_error\",\"StatusCode\":400}}",
                                "type": "invalid_request_error",
                            }
                        }),
                    )
                    .await
                    .unwrap();
                } else {
                    write_json_response(
                        &mut stream,
                        200,
                        &json!({
                            "id":"resp-reasoning-content",
                            "object":"response",
                            "status":"completed",
                            "model":body["model"],
                            "output":[],
                        }),
                    )
                    .await
                    .unwrap();
                    break 'connections;
                }
            }
        }
        attempts
    });
    let (config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model": model_alias(&provider_id, &model),
            "input":[
                {"type":"message","role":"assistant","content":[{"type":"output_text","text":"先看文件"}]},
                {"role":"user","content":[{"type":"input_text","text":"继续"}]},
            ],
            "store": false,
            "stream": false,
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.json::<Value>().await.unwrap()["id"],
        "resp-reasoning-content"
    );
    let attempts = upstream_task.await.unwrap();
    assert_eq!(attempts.len(), 2);
    assert_ne!(attempts[0]["input"][0]["type"], "reasoning");
    assert_eq!(attempts[1]["input"][0]["type"], "reasoning");
    assert_eq!(
        attempts[1]["input"][0]["content"][0]["text"],
        "(thinking unavailable)"
    );
    assert_eq!(attempts[1]["input"][1]["role"], "assistant");
    router.stop().await.unwrap();
}

#[tokio::test]
async fn chat_route_retries_reasoning_content_missing_with_a_placeholder() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let mut attempts = Vec::new();
        'connections: loop {
            let Ok((mut stream, _)) = upstream.accept().await else {
                break;
            };
            loop {
                let Ok(request) = read_http_request(&mut stream).await else {
                    continue 'connections;
                };
                let body = serde_json::from_slice::<Value>(&request.body).unwrap();
                attempts.push(body);
                if attempts.len() == 1 {
                    write_json_response(
                        &mut stream,
                        400,
                        &json!({
                            "error": {
                                "message": "the reasoning content from the previous turn must be passed back in thinking mode",
                                "type": "invalid_request_error",
                                "code": "reasoning_content_missing",
                            }
                        }),
                    )
                    .await
                    .unwrap();
                } else {
                    write_json_response(
                        &mut stream,
                        200,
                        &json!({
                            "id": "chatcmpl-reasoning",
                            "choices": [{
                                "index": 0,
                                "message": {"role": "assistant", "content": "ok"},
                                "finish_reason": "stop"
                            }]
                        }),
                    )
                    .await
                    .unwrap();
                    break 'connections;
                }
            }
        }
        attempts
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model": model_alias(&provider_id, &model),
            "input":[
                {"type":"message","role":"assistant","content":[{"type":"output_text","text":"先看文件"}]},
                {"role":"user","content":"继续"},
            ],
            "store": false,
            "stream": false,
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let attempts = upstream_task.await.unwrap();
    assert_eq!(attempts.len(), 2);
    assert!(
        attempts[0]["messages"][0]
            .get("reasoning_content")
            .is_none()
    );
    assert_eq!(
        attempts[1]["messages"][0]["reasoning_content"],
        "(thinking unavailable)"
    );
    assert_eq!(attempts[1]["messages"][0]["content"], "先看文件");
    router.stop().await.unwrap();
}

#[tokio::test]
async fn chat_route_retries_reasoning_content_missing_with_the_saved_summary() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let mut attempts = Vec::new();
        'connections: loop {
            let Ok((mut stream, _)) = upstream.accept().await else {
                break;
            };
            loop {
                let Ok(request) = read_http_request(&mut stream).await else {
                    continue 'connections;
                };
                let body = serde_json::from_slice::<Value>(&request.body).unwrap();
                attempts.push(body);
                if attempts.len() == 1 {
                    write_json_response(
                        &mut stream,
                        400,
                        &json!({
                            "error": {
                                "message": "the reasoning content from the previous turn must be passed back in thinking mode",
                                "type": "invalid_request_error",
                                "code": "reasoning_content_missing",
                            }
                        }),
                    )
                    .await
                    .unwrap();
                } else {
                    write_json_response(
                        &mut stream,
                        200,
                        &json!({
                            "id": "chatcmpl-summary",
                            "choices": [{
                                "index": 0,
                                "message": {"role": "assistant", "content": "ok"},
                                "finish_reason": "stop"
                            }]
                        }),
                    )
                    .await
                    .unwrap();
                    break 'connections;
                }
            }
        }
        attempts
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model": model_alias(&provider_id, &model),
            "input":[
                {
                    "type": "reasoning",
                    "summary": [{"type": "summary_text", "text": "先看文件"}],
                    "content": []
                },
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "已完成"}]},
                {"role": "user", "content": "继续"},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "第二轮"}]}
            ],
            "store": false,
            "stream": false,
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let attempts = upstream_task.await.unwrap();
    assert_eq!(attempts.len(), 2);
    assert!(
        attempts[0]["messages"][0]
            .get("reasoning_content")
            .is_none()
    );
    assert!(
        attempts[0]["messages"][2]
            .get("reasoning_content")
            .is_none()
    );
    assert_eq!(attempts[1]["messages"][0]["reasoning_content"], "先看文件");
    assert_eq!(attempts[1]["messages"][0]["content"], "已完成");
    assert_eq!(
        attempts[1]["messages"][2]["reasoning_content"],
        "(thinking unavailable)"
    );
    router.stop().await.unwrap();
}

#[tokio::test]
async fn deepseek_chat_route_sends_the_reasoning_summary_on_the_first_attempt() {
    let proxy = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let proxy_address = proxy.local_addr().unwrap();
    let proxy_task = tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        write_json_response(
            &mut stream,
            200,
            &json!({
                "id": "chatcmpl-deepseek",
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": "ok"},
                    "finish_reason": "stop"
                }]
            }),
        )
        .await
        .unwrap();
        (request.path, body)
    });
    let (mut config, provider_id, model) = router_config("http://api.deepseek.com/v1".into());
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    config.profiles[0].upstream_proxy = format!("http://{proxy_address}");
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model": model_alias(&provider_id, &model),
            "input":[
                {
                    "type": "reasoning",
                    "summary": [{"type": "summary_text", "text": "先看文件"}],
                    "content": []
                },
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "已完成"}]},
                {"role": "user", "content": "继续"}
            ],
            "store": false,
            "stream": false,
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let (path, body) = proxy_task.await.unwrap();
    assert_eq!(path, "http://api.deepseek.com/v1/chat/completions");
    assert_eq!(body["messages"][0]["reasoning_content"], "先看文件");
    assert_eq!(body["messages"][0]["content"], "已完成");
    assert!(body["messages"][1].get("reasoning_content").is_none());
    router.stop().await.unwrap();
}

#[tokio::test]
async fn stopping_router_aborts_connections_that_outlive_the_drain_deadline() {
    let router = LocalRouter::start(&CodeyConfig::default()).await.unwrap();
    let endpoint = router.endpoint();
    let port = endpoint
        .base_url
        .strip_prefix("http://127.0.0.1:")
        .and_then(|value| value.split('/').next())
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let mut connection = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    connection
        .write_all(
            format!(
                "POST /v1/responses HTTP/1.1\r\nauthorization: Bearer {}\r\ncontent-length: 1024\r\n\r\n{{",
                endpoint.token
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    tokio::task::yield_now().await;

    tokio::time::timeout(Duration::from_secs(1), router.stop())
        .await
        .expect("router shutdown should have a bounded drain")
        .unwrap();

    let mut byte = [0_u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(1), connection.read(&mut byte))
        .await
        .expect("managed connection should close with the router");
    assert!(matches!(read, Ok(0) | Err(_)));
}

#[tokio::test]
async fn header_limit_does_not_count_body_buffered_by_the_same_read() {
    let prefix = b"POST /v1/responses HTTP/1.1\r\ncontent-length: 2\r\nx-pad: ";
    let padding = "a".repeat(MAX_HEADER_BYTES - prefix.len());
    let request = format!("{}{}\r\n\r\nok", String::from_utf8_lossy(prefix), padding);
    let mut reader = request.as_bytes();

    let parsed = read_http_request(&mut reader).await.unwrap();

    assert_eq!(parsed.body, b"ok");
}

#[tokio::test]
async fn header_limit_still_rejects_an_oversized_header() {
    let prefix = b"GET /health HTTP/1.1\r\nx-pad: ";
    let padding = "a".repeat(MAX_HEADER_BYTES + 1 - prefix.len());
    let request = format!("{}{}\r\n\r\n", String::from_utf8_lossy(prefix), padding);
    let mut reader = request.as_bytes();

    let error = read_http_request(&mut reader).await.unwrap_err();

    assert!(error.to_string().contains("HTTP 请求头超过"));
}

#[test]
fn route_bindings_refresh_in_amortized_constant_time_and_evict_stale_entries() {
    let mut bindings = RouteBindings::default();
    for index in 0..MAX_ROUTE_BINDINGS {
        bindings.remember(&[format!("thread-id:{index}")], "route-a", false);
    }
    for _ in 0..(MAX_ROUTE_BINDINGS * 5) {
        bindings.remember(&["thread-id:0".to_string()], "route-b", false);
    }

    assert!(bindings.order.len() <= MAX_ROUTE_BINDINGS * 4);
    assert_eq!(
        bindings.route_for_keys(&["thread-id:0".to_string()]),
        Some("route-b".to_string())
    );

    bindings.remember(&["thread-id:new".to_string()], "route-c", false);
    assert_eq!(bindings.routes.len(), MAX_ROUTE_BINDINGS);
    assert!(bindings.routes.contains_key("thread-id:0"));
    assert!(bindings.routes.contains_key("thread-id:new"));
    assert!(!bindings.routes.contains_key("thread-id:1"));
}

#[test]
fn explicit_parent_switch_refreshes_session_fallback_without_child_overwrite() {
    let mut bindings = RouteBindings::default();
    let keys = [
        "thread-id:parent".to_string(),
        "session-id:tree".to_string(),
    ];
    bindings.remember(&keys, "route-a", false);
    bindings.remember(&keys, "route-b", false);

    assert_eq!(
        bindings.route_for_keys(&["session-id:tree".to_string()]),
        Some("route-a".to_string())
    );

    bindings.remember(&keys, "route-b", true);

    assert_eq!(
        bindings.route_for_keys(&["session-id:tree".to_string()]),
        Some("route-b".to_string())
    );
}

#[test]
fn request_binding_keys_keep_first_headers_and_session_alias_boundaries() {
    for (headers, expected) in [
        (
            vec![("Session-ID", " parent "), ("session-id", "ignored")],
            vec!["thread-id:parent", "session-id:parent"],
        ),
        (
            vec![
                ("Thread-ID", " child "),
                ("thread-id", "ignored"),
                ("session-id", " parent "),
            ],
            vec!["thread-id:child", "session-id:parent"],
        ),
        (
            vec![("thread-id", " "), ("session-id", "parent")],
            vec!["session-id:parent"],
        ),
        (vec![("session-id", " "), ("session-id", "ignored")], vec![]),
        (
            vec![("session-id", "parent"), ("X-OpenAI-Subagent", "")],
            vec!["session-id:parent"],
        ),
        (
            vec![("session-id", "parent"), ("X-Codex-Parent-Thread-ID", "")],
            vec!["session-id:parent"],
        ),
        (
            vec![("thread-id", "child\ninvalid"), ("session-id", "parent")],
            vec!["session-id:parent"],
        ),
    ] {
        let request = HttpRequest {
            method: "POST".into(),
            path: "/v1/responses".into(),
            headers: headers
                .into_iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            body: vec![],
            _body_budget_permit: None,
        };
        assert_eq!(
            request_binding_keys(&request),
            expected,
            "{:?}",
            request.headers
        );
    }
}

#[test]
fn request_log_codex_session_prefers_thread_and_falls_back_to_session() {
    let mut request = HttpRequest {
        method: "POST".into(),
        path: "/v1/responses".into(),
        headers: vec![
            ("session-id".into(), "session-tree".into()),
            ("thread-id".into(), "current-thread".into()),
        ],
        body: b"must-not-be-inspected".to_vec(),
        _body_budget_permit: None,
    };
    assert_eq!(
        request_log_codex_session(&request),
        (Some("current-thread"), false)
    );

    request.headers.retain(|(name, _)| name != "thread-id");
    assert_eq!(
        request_log_codex_session(&request),
        (Some("session-tree"), false)
    );
}

#[test]
fn request_log_parent_session_suppresses_child_identifiers() {
    let mut request = HttpRequest {
        method: "POST".into(),
        path: "/v1/responses".into(),
        headers: vec![
            ("x-codex-parent-thread-id".into(), "parent-thread".into()),
            ("thread-id".into(), "child-thread".into()),
            ("session-id".into(), "child-session".into()),
        ],
        body: b"child prompt must remain unrelated".to_vec(),
        _body_budget_permit: None,
    };
    assert_eq!(
        request_log_codex_session(&request),
        (Some("parent-thread"), true)
    );

    request.headers[0].1.clear();
    assert_eq!(request_log_codex_session(&request), (None, true));

    request.headers = vec![
        ("x-openai-subagent".into(), "codey_worker".into()),
        ("thread-id".into(), "child-thread".into()),
        ("session-id".into(), "child-session".into()),
    ];
    assert_eq!(request_log_codex_session(&request), (None, true));
}

#[test]
fn router_snapshot_maps_route_aliases_to_upstream_models() {
    let (config, provider_id, model) = router_config("https://relay.example/v1".to_string());

    let snapshot = RouterSnapshot::from_config(&config);
    let resolved = snapshot
        .target_for_model(&model_alias(&provider_id, &model))
        .unwrap();

    assert_eq!(
        resolved.route.upstream_url.as_ref().unwrap(),
        "https://relay.example/v1/responses"
    );
    assert_eq!(resolved.upstream_model, model);
    let raw = snapshot.target_for_model("provider-model").unwrap();
    assert_eq!(raw.route.provider_id, provider_id);
}

#[test]
fn historical_aliases_recover_after_route_deletion_disable_and_restart() {
    let (mut config, provider, model) = router_config("https://relay.example/v1".into());
    for legacy in ["codey", "old/relay"] {
        let mut old = config.profiles[0].clone();
        old.id = legacy.into();
        config.profiles.push(old);
        config
            .selected_models_by_provider
            .insert(legacy.into(), vec![model.clone()]);
    }
    config = config.normalize();
    config.profiles.retain(|route| route.id != "old/relay");
    config.selected_models_by_provider.remove("old/relay");
    config.selected_models_by_provider.remove("codey");
    let directory = tempfile::tempdir().unwrap();
    let store = crate::config::ConfigStore::new(directory.path().join("config.json"));
    store.save(&config).unwrap();
    let restored = store.load().unwrap();
    let snapshot = RouterSnapshot::from_config(&restored);
    for requested in [
        model.clone(),
        format!("CODEY/{model}"),
        model_alias("old/relay", &model),
    ] {
        let selected = snapshot
            .target_for_request(&requested, Some("old/relay"), Some("codey"))
            .unwrap();
        assert_eq!(selected.provider_id, provider);
        assert_eq!(selected.upstream_model, model);
        assert_eq!(selected.requested_model, requested);
    }
}

#[test]
fn raw_models_resolve_case_insensitively_and_preserve_slashes() {
    let (mut config, provider, _) = router_config("https://relay.example/v1".into());
    config.selected_models_by_provider.insert(
        provider,
        vec!["Vendor/Model".into(), "codey/vendor/model".into()],
    );
    let snapshot = RouterSnapshot::from_config(&config);
    for (requested, upstream) in [
        ("vendor/model", "Vendor/Model"),
        ("codey/vendor/model", "codey/vendor/model"),
        ("ROUTE-A/VENDOR/MODEL", "Vendor/Model"),
    ] {
        assert_eq!(
            snapshot.target_for_model(requested).unwrap().upstream_model,
            upstream
        );
    }
    assert!(snapshot.target_for_model("unknown/Vendor/Model").is_err());
    // `codey/` is no longer a recognised legacy prefix: without an alias
    // history entry it is just an unknown route prefix.
    assert!(
        snapshot
            .target_for_model("CODEY/codey/vendor/model")
            .is_err()
    );
    assert!(snapshot.target_for_model("codey/missing").is_err());
    assert!(
        snapshot
            .target_for_model("")
            .unwrap_err()
            .to_string()
            .contains("缺少 model")
    );
}

#[test]
fn raw_and_historical_models_keep_normalization_and_route_priority() {
    let (mut config, provider_a, _) = router_config("https://relay.example/v1".into());
    let mut route_b = config.profiles[0].clone();
    route_b.id = "route-b".into();
    config.profiles.push(route_b);
    for provider in [&provider_a, "route-b"] {
        config
            .selected_models_by_provider
            .insert(provider.into(), vec!["Vendor/Model".into()]);
    }
    config
        .model_alias_history
        .insert("retired/model".into(), " \tVENDOR/MODEL ".into());
    let snapshot = RouterSnapshot::from_config(&config);
    for requested in [" \tVENDOR/MODEL ", " \tRETIRED/MODEL "] {
        for (hint, binding, provider) in [
            (
                Some(provider_a.as_str()),
                Some("route-b"),
                provider_a.as_str(),
            ),
            (Some("missing"), Some("route-b"), "route-b"),
            (None, Some(provider_a.as_str()), provider_a.as_str()),
        ] {
            let selected = snapshot
                .target_for_request(requested, hint, binding)
                .unwrap();
            assert_eq!(selected.provider_id, provider);
            assert_eq!(selected.upstream_model, "Vendor/Model");
            assert_eq!(selected.requested_model, requested.trim());
        }
        let error = snapshot.target_for_model(requested).unwrap_err();
        assert!(format!("{error:#}").contains(&format!(
            "模型 {} 同时存在于多条线路，缺少明确的 Codey 线路元数据",
            requested.trim()
        )));
    }
}

#[test]
fn historical_aliases_require_an_unambiguous_route_and_never_override_active_aliases() {
    let (mut config, provider, model) = router_config("https://relay.example/v1".into());
    let mut second = config.profiles[0].clone();
    second.id = "route-b".into();
    config.profiles.push(second);
    config
        .selected_models_by_provider
        .insert("route-b".into(), vec![model.clone()]);
    let legacy = model_alias("retired-route", &model);
    config
        .model_alias_history
        .insert(legacy.clone(), model.clone());
    let mut config = config.normalize();
    let snapshot = RouterSnapshot::from_config(&config);
    let error = snapshot.target_for_model(&legacy).unwrap_err();
    assert!(format!("{error:#}").contains("缺少明确"));
    for (hint, binding) in [(Some("route-b"), None), (None, Some("route-b"))] {
        assert_eq!(
            snapshot
                .target_for_request(&legacy, hint, binding)
                .unwrap()
                .provider_id,
            "route-b"
        );
    }
    let explicit = model_alias(&provider, &model);
    assert_eq!(
        snapshot
            .target_for_request(&explicit, Some("route-b"), Some("route-b"))
            .unwrap()
            .provider_id,
        provider
    );
    config.profiles[0].name = "Renamed display label".into();
    assert_eq!(
        RouterSnapshot::from_config(&config)
            .target_for_model(&explicit)
            .unwrap()
            .provider_id,
        provider
    );
}

#[test]
fn historical_upstream_ids_are_not_recursively_interpreted_as_active_aliases() {
    let (mut config, provider, _) = router_config("https://relay.example/v1".into());
    config.model_alias_history.insert(
        "old/route-a/provider-model".into(),
        "route-a/provider-model".into(),
    );
    let snapshot = RouterSnapshot::from_config(&config);
    assert!(
        snapshot
            .target_for_model("old/route-a/provider-model")
            .is_err()
    );
    config
        .selected_models_by_provider
        .get_mut(&provider)
        .unwrap()
        .push("route-a/provider-model".into());
    assert_eq!(
        RouterSnapshot::from_config(&config)
            .target_for_model("old/route-a/provider-model")
            .unwrap()
            .upstream_model,
        "route-a/provider-model"
    );
}

#[test]
fn router_snapshot_keeps_all_third_party_routes_active_at_once() {
    let (mut config, provider_a, model) = router_config("https://relay-a.example/v1".to_string());
    let mut route_b = config.profiles[0].clone();
    route_b.id = "route-b".into();
    route_b.name = "Relay B".into();
    route_b.base_url = "https://relay-b.example/v1".into();
    route_b.api_key = "sk-route-b".into();
    route_b.normalize();
    let provider_b = route_b.provider_id().to_string();
    config.profiles.push(route_b);
    config
        .selected_models_by_provider
        .insert(provider_b.clone(), vec![model.clone()]);

    let snapshot = RouterSnapshot::from_config(&config);
    let resolved_a = snapshot
        .target_for_model(&model_alias(&provider_a, &model))
        .unwrap();
    let resolved_b = snapshot
        .target_for_model(&model_alias(&provider_b, &model))
        .unwrap();

    assert_eq!(
        resolved_a.route.upstream_url.as_ref().unwrap(),
        "https://relay-a.example/v1/responses"
    );
    assert_eq!(
        resolved_b.route.upstream_url.as_ref().unwrap(),
        "https://relay-b.example/v1/responses"
    );
    assert_eq!(snapshot.model_aliases().len(), 2);
    assert_eq!(snapshot.model_ids(), vec![model.clone()]);
    assert!(snapshot.target_for_model(&model).is_err());
    let hinted = snapshot
        .target_for_request(&model, Some(&provider_b), None)
        .unwrap();
    assert_eq!(hinted.route.provider_id, provider_b);
    let qualified_alias_with_stale_hint = snapshot
        .target_for_request(&model_alias(&provider_a, &model), Some(&provider_b), None)
        .unwrap();
    assert_eq!(
        qualified_alias_with_stale_hint.route.provider_id,
        provider_a
    );
    assert_eq!(qualified_alias_with_stale_hint.upstream_model, model);
}

#[test]
fn stale_thread_binding_yields_to_only_an_unambiguous_new_model() {
    let (mut config, provider_a, model_a) = router_config("https://relay-a.example/v1".to_string());
    let mut route_b = config.profiles[0].clone();
    route_b.id = "route-b".into();
    route_b.name = "Relay B".into();
    route_b.base_url = "https://relay-b.example/v1".into();
    route_b.api_key = "sk-route-b".into();
    route_b.normalize();
    let provider_b = route_b.provider_id().to_string();
    let model_b = "new-model".to_string();
    config.profiles.push(route_b);
    config
        .selected_models_by_provider
        .insert(provider_b.clone(), vec![model_b.clone()]);

    let snapshot = RouterSnapshot::from_config(&config);
    let switched = snapshot
        .target_for_request(&model_b, None, Some(&provider_a))
        .unwrap();
    assert_eq!(switched.route.provider_id, provider_b);
    assert_eq!(switched.upstream_model, model_b);
    let switched_with_replayed_hint = snapshot
        .target_for_request(&model_b, Some(&provider_a), Some(&provider_a))
        .unwrap();
    assert_eq!(switched_with_replayed_hint.route.provider_id, provider_b);
    assert_eq!(switched_with_replayed_hint.upstream_model, model_b);
    let switched_with_unbound_replayed_hint = snapshot
        .target_for_request("new-model", Some(&provider_a), None)
        .unwrap();
    assert_eq!(
        switched_with_unbound_replayed_hint.route.provider_id,
        provider_b
    );

    let mut route_c = config.profiles[0].clone();
    route_c.id = "route-c".into();
    route_c.name = "Relay C".into();
    route_c.base_url = "https://relay-c.example/v1".into();
    route_c.api_key = "sk-route-c".into();
    route_c.normalize();
    let provider_c = route_c.provider_id().to_string();
    config.profiles.push(route_c);
    config
        .selected_models_by_provider
        .insert(provider_c, vec!["new-model".into()]);
    let ambiguous = RouterSnapshot::from_config(&config)
        .target_for_request("new-model", Some(&provider_a), Some(&provider_a))
        .unwrap_err()
        .to_string();
    assert!(ambiguous.contains("缺少明确"));

    let unchanged = snapshot
        .target_for_request(&model_a, None, Some(&provider_a))
        .unwrap();
    assert_eq!(unchanged.route.provider_id, provider_a);
}

#[test]
fn router_does_not_invent_models_for_an_unconfigured_api_route() {
    let (mut config, provider_id, _) = router_config("https://relay.example/v1".to_string());
    config.selected_models_by_provider.remove(&provider_id);

    let snapshot = RouterSnapshot::from_config(&config);

    assert!(snapshot.model_aliases().is_empty());
    assert!(
        snapshot
            .target_for_model(&model_alias(&provider_id, "gpt-5.6-sol"))
            .is_err()
    );
}

#[test]
fn official_looking_ids_declared_on_an_api_route_remain_route_scoped() {
    let (mut config, provider_id, _) = router_config("https://relay.example/v1".to_string());
    config.selected_models_by_provider.remove(&provider_id);
    config
        .declared_official_models_by_provider
        .insert(provider_id.clone(), vec!["gpt-5.6-sol".into()]);

    let snapshot = RouterSnapshot::from_config(&config);
    let resolved = snapshot
        .target_for_model(&model_alias(&provider_id, "gpt-5.6-sol"))
        .unwrap();

    assert_eq!(resolved.route.provider_id, provider_id);
    assert_eq!(resolved.upstream_model, "gpt-5.6-sol");
}

#[test]
fn official_account_models_enter_the_router_only_when_login_is_available() {
    let mut official = ProviderProfile::new("OpenAI 官方直登");
    official.id = crate::config::DERIVED_OFFICIAL_PROFILE_ID.into();
    official.source_provider_id = Some("openai".into());
    official.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    official.normalize();
    let mut config = CodeyConfig {
        active_profile_id: official.id.clone(),
        profiles: vec![official],
        official_account_available_this_launch: true,
        ..CodeyConfig::default()
    }
    .normalize();
    config
        .selected_models_by_provider
        .insert("openai".into(), vec!["gpt-5.6-sol".into()]);

    let snapshot = RouterSnapshot::from_config(&config);
    let official_alias = model_alias("openai", "gpt-5.6-sol");
    let resolved = snapshot.target_for_model(&official_alias).unwrap();

    assert_eq!(resolved.route.provider_id, "openai");
    assert!(resolved.route.official_account);
    assert!(resolved.route.supports_websockets);
    assert_eq!(
        resolved.route.upstream_url.as_ref().unwrap(),
        &format!("{CHATGPT_CODEX_BASE_URL}/responses")
    );
    assert_eq!(
        resolved.route.upstream_compact_url.as_ref().unwrap(),
        &format!("{CHATGPT_CODEX_BASE_URL}/responses/compact")
    );
    assert_eq!(
        resolved.route.upstream_websocket_url.as_ref().unwrap(),
        &format!(
            "{}/responses",
            CHATGPT_CODEX_BASE_URL.replacen("https://", "wss://", 1)
        )
    );
    assert_eq!(resolved.upstream_model, "gpt-5.6-sol");
    let raw = snapshot.target_for_model("gpt-5.6-sol").unwrap();
    assert_eq!(raw.route.provider_id, "openai");
    let auto_review = snapshot.target_for_model(CODEX_AUTO_REVIEW_MODEL).unwrap();
    assert_eq!(auto_review.route.provider_id, "openai");
    assert_eq!(auto_review.upstream_model, CODEX_AUTO_REVIEW_MODEL);

    let mut mixed = config.clone();
    let mut relay = ProviderProfile::new("Relay");
    relay.id = "relay".into();
    relay.base_url = "https://relay.example/v1".into();
    relay.api_key = "relay-key".into();
    relay.normalize();
    let relay_id = relay.provider_id().to_string();
    mixed.profiles.push(relay);
    mixed
        .selected_models_by_provider
        .insert(relay_id.clone(), vec!["gpt-5.6-sol".into()]);
    let mixed_snapshot = RouterSnapshot::from_config(&mixed);
    assert_eq!(
        mixed_snapshot
            .target_for_model("gpt-5.6-sol")
            .unwrap()
            .route
            .provider_id,
        "openai"
    );
    assert_eq!(
        mixed_snapshot
            .target_for_request("gpt-5.6-sol", Some(&relay_id), None)
            .unwrap()
            .route
            .provider_id,
        relay_id
    );

    let mut api_key_launch = config;
    api_key_launch.official_account_available_this_launch = false;
    assert!(!api_key_launch.runtime_supports_websockets());
    assert!(
        RouterSnapshot::from_config(&api_key_launch)
            .target_for_model(&official_alias)
            .is_err()
    );
    assert!(
        RouterSnapshot::from_config(&api_key_launch)
            .target_for_model(CODEX_AUTO_REVIEW_MODEL)
            .is_err()
    );
}

#[test]
fn official_account_route_uses_a_saved_gateway_instead_of_the_default() {
    let mut official = ProviderProfile::new("官方账号1");
    official.id = crate::config::DERIVED_OFFICIAL_PROFILE_ID.into();
    official.source_provider_id = Some("openai".into());
    official.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    official.base_url = "https://gateway.example/backend-api/codex/".into();
    official.normalize();
    let mut config = CodeyConfig {
        active_profile_id: official.id.clone(),
        profiles: vec![official],
        official_account_available_this_launch: true,
        ..CodeyConfig::default()
    }
    .normalize();
    config
        .selected_models_by_provider
        .insert("openai".into(), vec!["gpt-5.6-sol".into()]);

    let resolved = RouterSnapshot::from_config(&config)
        .target_for_model(&model_alias("openai", "gpt-5.6-sol"))
        .unwrap();

    assert_eq!(
        resolved.route.upstream_url.as_ref().unwrap(),
        "https://gateway.example/backend-api/codex/responses"
    );
    assert_eq!(
        resolved.route.upstream_compact_url.as_ref().unwrap(),
        "https://gateway.example/backend-api/codex/responses/compact"
    );
    assert_eq!(
        resolved.route.upstream_websocket_url.as_ref().unwrap(),
        "wss://gateway.example/backend-api/codex/responses"
    );
}

#[test]
fn stored_official_account_routes_serve_requests_without_the_default_login() {
    let mut first = ProviderProfile::new("主力账号");
    first.id = crate::config::official_profile_id("acct-one");
    first.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    first.official_account_id = Some("acct-one".into());
    first.normalize();
    let mut second = ProviderProfile::new("备用账号");
    second.id = crate::config::official_profile_id("acct-two");
    second.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    second.official_account_id = Some("acct-two".into());
    second.normalize();
    let first_id = first.provider_id().to_string();
    let second_id = second.provider_id().to_string();

    let mut config = CodeyConfig {
        active_profile_id: first_id.clone(),
        profiles: vec![first, second],
        // 默认登录缺失时，存储账号的线路仍然由本地路由直接转发。
        official_account_available_this_launch: false,
        ..CodeyConfig::default()
    }
    .normalize();
    for provider_id in [&first_id, &second_id] {
        config
            .selected_models_by_provider
            .insert(provider_id.clone(), vec!["gpt-5.6-sol".into()]);
    }

    let snapshot = RouterSnapshot::from_config(&config);
    let first_target = snapshot
        .target_for_model(&model_alias(&first_id, "gpt-5.6-sol"))
        .unwrap();
    let second_target = snapshot
        .target_for_model(&model_alias(&second_id, "gpt-5.6-sol"))
        .unwrap();

    assert_eq!(first_target.route.provider_id, first_id);
    assert_eq!(second_target.route.provider_id, second_id);
    assert!(first_target.route.official_account);
    assert!(second_target.route.official_account);
    assert_eq!(first_target.upstream_model, "gpt-5.6-sol");
    // 每个账号使用独立的连接池身份，登录状态不会互相影响。
    assert_ne!(
        first_target.route.context_config,
        second_target.route.context_config
    );
}

#[test]
fn codex_login_route_outranks_stored_accounts_for_default_quota() {
    let login = OfficialRouteAuth {
        account_id: "test-default".into(),
        email: None,
        path: std::path::PathBuf::from("/codex/home/auth.json"),
        record_path: std::path::PathBuf::from("/codey/accounts/test-default.json"),
        siwc_path: None,
        accepts_incoming_authorization: true,
    };
    let idle = OfficialRouteAuth {
        account_id: "test-idle".into(),
        email: None,
        path: std::path::PathBuf::from("/codey/accounts/test-idle.json"),
        record_path: std::path::PathBuf::from("/codey/accounts/test-idle.json"),
        siwc_path: None,
        accepts_incoming_authorization: false,
    };
    assert!(default_route_rank(Some(&login)) < default_route_rank(Some(&idle)));
    assert!(default_route_rank(Some(&login)) < default_route_rank(None));
}

#[test]
fn unqualified_official_requests_use_one_deterministic_account() {
    let mut first = ProviderProfile::new("备用账号");
    first.id = crate::config::official_profile_id("test-route-a");
    first.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    first.official_account_id = Some("test-route-a".into());
    first.normalize();
    let mut second = ProviderProfile::new("主力账号");
    second.id = crate::config::official_profile_id("test-route-b");
    second.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    second.official_account_id = Some("test-route-b".into());
    second.normalize();
    let first_id = first.provider_id().to_string();
    let second_id = second.provider_id().to_string();

    let mut config = CodeyConfig {
        active_profile_id: first_id.clone(),
        profiles: vec![first, second],
        official_account_available_this_launch: false,
        ..CodeyConfig::default()
    }
    .normalize();
    for provider_id in [&first_id, &second_id] {
        config
            .selected_models_by_provider
            .insert(provider_id.clone(), vec!["gpt-5.6-sol".into()]);
    }

    let snapshot = RouterSnapshot::from_config(&config);
    // 没有账号信息的请求固定落到第一条官方线路，不依赖哈希表顺序。
    assert_eq!(
        snapshot.default_official_provider.as_deref(),
        Some(first_id.as_str())
    );
    let target = snapshot
        .target_for_request("gpt-5.6-sol", None, None)
        .unwrap();
    assert_eq!(target.route.provider_id, first_id);
    assert_eq!(target.upstream_model, "gpt-5.6-sol");
}

#[test]
fn auto_review_uses_a_capable_bound_route_and_otherwise_prefers_official() {
    let (mut config, third_party_provider, _) =
        router_config("https://relay.example/v1".to_string());
    config.profiles[0].supports_auto_review = true;
    let mut official = ProviderProfile::new("OpenAI 官方直登");
    official.id = crate::config::DERIVED_OFFICIAL_PROFILE_ID.into();
    official.source_provider_id = Some("openai".into());
    official.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    official.normalize();
    config.profiles.push(official);
    config.official_account_available_this_launch = true;
    config
        .selected_models_by_provider
        .insert("openai".into(), vec!["gpt-5.6-sol".into()]);
    let snapshot = RouterSnapshot::from_config(&config);

    let bound = snapshot
        .target_for_request(CODEX_AUTO_REVIEW_MODEL, None, Some(&third_party_provider))
        .unwrap();
    assert_eq!(bound.route.provider_id, third_party_provider);

    let unbound = snapshot
        .target_for_request(CODEX_AUTO_REVIEW_MODEL, None, None)
        .unwrap();
    assert_eq!(unbound.route.provider_id, "openai");
}

#[test]
fn auto_review_is_not_invented_for_an_unsupported_third_party_route() {
    let (mut config, provider_id, _) = router_config("https://relay.example/v1".to_string());
    config
        .upstream_models_by_provider
        .insert(provider_id, vec![CODEX_AUTO_REVIEW_MODEL.into()]);

    assert!(
        RouterSnapshot::from_config(&config)
            .target_for_model(CODEX_AUTO_REVIEW_MODEL)
            .is_err()
    );
}

#[test]
fn auto_review_falls_back_to_the_misc_model_only_without_a_capable_route() {
    let (mut config, provider_id, model) = router_config("https://relay.example/v1".to_string());
    config.misc_model = format!("{provider_id}/{model}");
    let snapshot = RouterSnapshot::from_config(&config);

    // 没有线路支持专用复核模型时，请求落到杂事模型，并保留原始请求名。
    let fallback = snapshot
        .target_for_model(CODEX_AUTO_REVIEW_MODEL)
        .expect("misc model should serve the review request");
    assert_eq!(fallback.provider_id, provider_id);
    assert_eq!(fallback.upstream_model, model);
    assert_eq!(fallback.requested_model, CODEX_AUTO_REVIEW_MODEL);
    assert_eq!(
        fallback.fallback_reason.as_deref(),
        Some("auto_review_misc_model")
    );

    // 有线路声明支持专用复核模型后仍优先使用专用模型。
    config.upstream_models_by_provider.insert(
        provider_id.clone(),
        vec![CODEX_AUTO_REVIEW_MODEL.to_string()],
    );
    config.profiles[0].supports_auto_review = true;
    let snapshot = RouterSnapshot::from_config(&config);
    let dedicated = snapshot.target_for_model(CODEX_AUTO_REVIEW_MODEL).unwrap();
    assert_eq!(dedicated.upstream_model, CODEX_AUTO_REVIEW_MODEL);
    assert!(dedicated.fallback_reason.is_none());
}

#[test]
fn auto_review_misc_fallback_never_uses_historical_routes() {
    let (mut config, provider_id, model) = router_config("https://relay.example/v1".into());
    for source in [model.as_str(), CODEX_AUTO_REVIEW_MODEL] {
        config.misc_model = format!("removed-route/{source}");
        config
            .model_alias_history
            .insert(config.misc_model.clone(), source.into());
        let snapshot = RouterSnapshot::from_config(&config);
        assert!(snapshot.target_for_model(CODEX_AUTO_REVIEW_MODEL).is_err());
    }

    config.misc_model = format!("{provider_id}/{model}");
    config.remember_model_aliases();
    let mut other = config.profiles[0].clone();
    other.id = "other-route".into();
    other.source_provider_id = None;
    config
        .selected_models_by_provider
        .insert(other.provider_id().into(), vec![model.clone()]);
    config.profiles.push(other);
    config.profiles[0].enabled = false;
    let snapshot = RouterSnapshot::from_config(&config);
    assert!(snapshot.target_for_model(CODEX_AUTO_REVIEW_MODEL).is_err());
    // 普通历史会话仍可迁移，杂事模型的供应商绑定单独受到保护。
    assert_eq!(
        snapshot
            .target_for_model(&config.misc_model)
            .unwrap()
            .provider_id,
        "other-route"
    );

    config.profiles.remove(0);
    assert!(
        RouterSnapshot::from_config(&config)
            .target_for_model(CODEX_AUTO_REVIEW_MODEL)
            .is_err()
    );
}

#[test]
fn auto_review_misc_fallback_keeps_its_explicit_route_and_snapshot() {
    let (mut config, provider_id, model) = router_config("https://relay.example/v1".into());
    let mut other = config.profiles[0].clone();
    other.id = "other-route".into();
    other.source_provider_id = None;
    config
        .selected_models_by_provider
        .insert(other.provider_id().into(), vec![model.clone()]);
    config.profiles.push(other);
    config.misc_model = format!("{provider_id}/{model}");
    let old_snapshot = RouterSnapshot::from_config(&config);
    assert_eq!(
        old_snapshot
            .target_for_request(
                CODEX_AUTO_REVIEW_MODEL,
                Some("other-route"),
                Some("other-route")
            )
            .unwrap()
            .provider_id,
        provider_id
    );
    config.misc_model = format!("other-route/{model}");
    let new_snapshot = RouterSnapshot::from_config(&config);
    assert_eq!(
        old_snapshot
            .target_for_model(CODEX_AUTO_REVIEW_MODEL)
            .unwrap()
            .provider_id,
        provider_id
    );
    assert_eq!(
        new_snapshot
            .target_for_model(CODEX_AUTO_REVIEW_MODEL)
            .unwrap()
            .provider_id,
        "other-route"
    );
    config.misc_model = model;
    assert!(
        RouterSnapshot::from_config(&config)
            .target_for_model(CODEX_AUTO_REVIEW_MODEL)
            .is_err()
    );
}

#[test]
fn auto_review_keeps_failing_without_a_usable_misc_model() {
    let (mut config, provider_id, _) = router_config("https://relay.example/v1".to_string());
    config.misc_model = format!("{provider_id}/missing-model");
    assert!(
        RouterSnapshot::from_config(&config)
            .target_for_model(CODEX_AUTO_REVIEW_MODEL)
            .is_err()
    );

    config.misc_model = CODEX_AUTO_REVIEW_MODEL.to_string();
    assert!(
        RouterSnapshot::from_config(&config)
            .target_for_model(CODEX_AUTO_REVIEW_MODEL)
            .is_err()
    );
}

#[test]
fn third_party_routes_forward_codex_identity_without_chatgpt_account_headers() {
    assert!(should_forward_incoming_header("chatgpt-account-id", true));
    assert!(should_forward_incoming_header("x-openai-originator", true));
    assert!(!should_forward_incoming_header("chatgpt-account-id", false));
    assert!(should_forward_incoming_header("x-openai-originator", false));
    assert!(should_forward_incoming_header("user-agent", false));
    assert!(should_forward_incoming_header(
        "x-codex-installation-id",
        false
    ));
    assert!(should_forward_incoming_header("x-codex-window-id", false));
    assert!(should_forward_incoming_header("originator", false));
    assert!(should_forward_incoming_header("x-stainless-os", false));
    assert!(should_forward_incoming_header("thread-id", false));
    assert!(should_forward_incoming_header("session-id", false));
    assert!(should_forward_incoming_header("prompt-cache-key", false));
    assert!(should_forward_incoming_header("prompt_cache_key", false));
    assert!(should_forward_incoming_header("x-codex-turn-state", false));
    assert!(!should_forward_incoming_header("authorization", true));
    assert!(!should_forward_incoming_header(ROUTER_AUTH_HEADER, true));
    assert!(!should_forward_incoming_header(ROUTE_METADATA_KEY, true));
    assert!(!should_forward_incoming_header(TURN_METADATA_HEADER, false));
    assert!(!should_forward_incoming_header("x-codey-request-id", true));
    assert!(!should_forward_incoming_header("X-Codey-Anything", false));
    assert!(should_forward_incoming_header("accept", false));
}

#[test]
fn routing_hint_model_follows_the_resolved_upstream_model() {
    let mut headers = HeaderMap::new();
    align_routing_hint_model(&mut headers, "provider-model");
    assert!(headers.is_empty());

    headers.insert(
        HeaderName::from_static(ROUTING_HINT_HEADER),
        HeaderValue::from_static("model=route%20a/provider-model;tier=priority"),
    );
    align_routing_hint_model(&mut headers, "provider-model");
    assert_eq!(
        headers[ROUTING_HINT_HEADER],
        HeaderValue::from_static("model=provider-model;tier=priority")
    );

    // 已经一致时不改写；无 model 段时保留原值。
    headers.insert(
        HeaderName::from_static(ROUTING_HINT_HEADER),
        HeaderValue::from_static("tier=priority"),
    );
    align_routing_hint_model(&mut headers, "provider-model");
    assert_eq!(
        headers[ROUTING_HINT_HEADER],
        HeaderValue::from_static("tier=priority")
    );
}

#[test]
fn routing_hint_model_preserves_segment_and_duplicate_header_rules() {
    for (original, upstream, expected) in [
        ("", "provider-model", ""),
        (
            " ; tier=priority ;; Model=alias ;model =alias;",
            "provider-model",
            " ; tier=priority ;; Model=alias ;model =alias;",
        ),
        (
            "model=provider-model;; tier=priority;",
            "provider-model",
            "model=provider-model;; tier=priority;",
        ),
        (
            " ; model=provider-model \t;;model=alias; Model=alias ;",
            "provider-model",
            " ;model=provider-model;;model=provider-model; Model=alias ;",
        ),
        ("model=alias;model=other", "a;b", "model=a;b;model=a;b"),
        ("tier=priority", "invalid\nmodel", "tier=priority"),
    ] {
        let mut headers = HeaderMap::new();
        headers.append(
            HeaderName::from_static(ROUTING_HINT_HEADER),
            HeaderValue::from_str(original).unwrap(),
        );
        headers.append(
            HeaderName::from_static(ROUTING_HINT_HEADER),
            HeaderValue::from_static("model=second"),
        );
        align_routing_hint_model(&mut headers, upstream);
        let values = headers
            .get_all(ROUTING_HINT_HEADER)
            .iter()
            .collect::<Vec<_>>();
        assert_eq!(values[0], expected, "{original:?}");
        assert_eq!(values.len(), if original == expected { 2 } else { 1 });
        if values.len() == 2 {
            assert_eq!(values[1], "model=second");
        }
    }
}

#[test]
fn routing_hint_model_removes_invalid_headers_only_when_rewritten() {
    for (original, upstream) in [
        (
            HeaderValue::from_bytes(b"model=\xff").unwrap(),
            "provider-model",
        ),
        (HeaderValue::from_static("model=alias"), "invalid\nmodel"),
    ] {
        let mut headers = HeaderMap::new();
        headers.append(HeaderName::from_static(ROUTING_HINT_HEADER), original);
        headers.append(
            HeaderName::from_static(ROUTING_HINT_HEADER),
            HeaderValue::from_static("model=second"),
        );
        align_routing_hint_model(&mut headers, upstream);
        assert!(!headers.contains_key(ROUTING_HINT_HEADER));
    }
}

#[test]
fn upstream_response_headers_forward_end_to_end_values_only() {
    assert!(should_forward_upstream_response_header(
        "x-codex-turn-state"
    ));
    assert!(should_forward_upstream_response_header("x-models-etag"));
    assert!(should_forward_upstream_response_header("set-cookie"));
    assert!(!should_forward_upstream_response_header("Content-Type"));
    assert!(!should_forward_upstream_response_header("content-length"));
    assert!(!should_forward_upstream_response_header("Connection"));
    assert!(!should_forward_upstream_response_header(
        "transfer-encoding"
    ));
    assert!(!should_forward_upstream_response_header(
        "X-Codey-Request-Id"
    ));
}

#[test]
fn generated_prompt_cache_key_is_stable_and_scoped() {
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer token-a"));
    headers.insert(
        HeaderName::from_static(CHATGPT_ACCOUNT_ID_HEADER),
        HeaderValue::from_static("acct-a"),
    );
    let key = stable_prompt_cache_key(
        "route-a",
        "https://api.example/v1/responses",
        "model-a",
        &headers,
    );
    assert_eq!(
        key,
        stable_prompt_cache_key(
            "route-a",
            "https://api.example/v1/responses",
            "model-a",
            &headers,
        )
    );
    // 生成的缓存键对上游呈现为普通 UUID，不携带 Codey 标识。
    assert!(crate::uuid::Uuid::parse_str(&key).is_ok());
    assert!(!key.to_ascii_lowercase().contains("codey"));

    let mut refreshed_auth = headers.clone();
    refreshed_auth.insert(AUTHORIZATION, HeaderValue::from_static("Bearer token-b"));
    assert_eq!(
        key,
        stable_prompt_cache_key(
            "route-a",
            "https://api.example/v1/responses",
            "model-a",
            &refreshed_auth,
        ),
        "account identity should keep the key stable across token refreshes"
    );
    assert_ne!(
        key,
        stable_prompt_cache_key(
            "route-b",
            "https://api.example/v1/responses",
            "model-a",
            &headers,
        )
    );
    assert_ne!(
        key,
        stable_prompt_cache_key(
            "route-a",
            "https://api.example/v1/responses",
            "model-b",
            &headers,
        )
    );
    let mut changed_account = headers;
    changed_account.insert(
        HeaderName::from_static(CHATGPT_ACCOUNT_ID_HEADER),
        HeaderValue::from_static("acct-b"),
    );
    assert_ne!(
        key,
        stable_prompt_cache_key(
            "route-a",
            "https://api.example/v1/responses",
            "model-a",
            &changed_account,
        )
    );
    let mut api_key_headers = HeaderMap::new();
    api_key_headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer token-a"));
    let api_key_identity = stable_prompt_cache_key(
        "route-a",
        "https://api.example/v1/responses",
        "model-a",
        &api_key_headers,
    );
    api_key_headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer token-b"));
    assert_ne!(
        api_key_identity,
        stable_prompt_cache_key(
            "route-a",
            "https://api.example/v1/responses",
            "model-a",
            &api_key_headers,
        )
    );
}

#[test]
fn generated_prompt_cache_key_never_overrides_caller_input() {
    let body = json!({"model":"model-a","input":"hello"});
    let mut generated_headers = HeaderMap::new();
    assert!(ensure_native_prompt_cache_key(
        &mut generated_headers,
        &body,
        "route-a",
        "https://api.example/v1/responses",
        "model-a",
    ));
    assert!(generated_headers.contains_key(PROMPT_CACHE_KEY_HEADER));

    let mut caller_headers = HeaderMap::new();
    caller_headers.insert(
        HeaderName::from_static(PROMPT_CACHE_KEY_HEADER),
        HeaderValue::from_static("caller-key"),
    );
    assert!(!ensure_native_prompt_cache_key(
        &mut caller_headers,
        &body,
        "route-a",
        "https://api.example/v1/responses",
        "model-a",
    ));
    assert_eq!(
        caller_headers[PROMPT_CACHE_KEY_HEADER],
        HeaderValue::from_static("caller-key")
    );

    let mut body_key_headers = HeaderMap::new();
    assert!(!ensure_native_prompt_cache_key(
        &mut body_key_headers,
        &json!({"model":"model-a","prompt_cache_key":"body-key"}),
        "route-a",
        "https://api.example/v1/responses",
        "model-a",
    ));
    assert!(!body_key_headers.contains_key(PROMPT_CACHE_KEY_HEADER));
}

#[test]
fn local_router_bearer_token_is_not_reused_as_openai_oauth() {
    let request = HttpRequest {
        method: "POST".to_string(),
        path: "/v1/responses".to_string(),
        headers: vec![
            (
                "authorization".to_string(),
                "Bearer codey-router-token".to_string(),
            ),
            (
                CHATGPT_ACCOUNT_ID_HEADER.to_string(),
                "acct-stale-downstream".to_string(),
            ),
        ],
        body: Vec::new(),
        _body_budget_permit: None,
    };

    assert_eq!(
        incoming_openai_authorization(&request, "Bearer codey-router-token"),
        None
    );
    assert_eq!(
        incoming_openai_authorization(&request, "Bearer another-router-token"),
        Some("Bearer codey-router-token")
    );
}

#[tokio::test]
async fn official_upstream_auth_prefers_incoming_oauth_over_auth_json() {
    let request = HttpRequest {
        method: "POST".to_string(),
        path: "/v1/responses".to_string(),
        headers: vec![
            (
                "authorization".to_string(),
                "Bearer chatgpt-oauth".to_string(),
            ),
            (
                CHATGPT_ACCOUNT_ID_HEADER.to_string(),
                "acct-incoming".to_string(),
            ),
        ],
        body: Vec::new(),
        _body_budget_permit: None,
    };

    let auth_cache = Mutex::new(crate::account_usage::OfficialAuthCaches::default());
    let auth = resolve_official_upstream_auth(
        &request,
        "Bearer codey-router-token",
        Path::new("/missing-auth.json"),
        &auth_cache,
        true,
    )
    .await
    .unwrap();
    assert_eq!(auth.authorization, "Bearer chatgpt-oauth");
    assert_eq!(auth.account_id.as_deref(), Some("acct-incoming"));
}

/// 测试用无签名 JWT：只填充本地路由需要读取的签发时间。
fn unsigned_access_token(issued_at: u64) -> String {
    use base64::Engine as _;
    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&json!({ "iat": issued_at, "exp": issued_at + 100_000 })).unwrap(),
    );
    format!("{header}.{payload}.sig")
}

#[test]
fn newer_stored_token_supersedes_a_stale_incoming_bearer_token() {
    let stale = unsigned_access_token(1_000);
    let fresh = unsigned_access_token(2_000);
    assert!(stored_token_supersedes_incoming(
        &format!("Bearer {stale}"),
        &fresh
    ));
    // 客户端手里的令牌更新时继续沿用请求头里的那一份。
    assert!(!stored_token_supersedes_incoming(
        &format!("Bearer {fresh}"),
        &stale
    ));
    // 令牌相同时不必改写请求头。
    assert!(!stored_token_supersedes_incoming(
        &format!("Bearer {fresh}"),
        &fresh
    ));
    // 账号文件不是可比较的新式令牌时保持原有行为。
    assert!(!stored_token_supersedes_incoming(
        &format!("Bearer {fresh}"),
        "opaque-access-token"
    ));
    // 请求头不是可解读的 JWT 而账号文件里是完整登录令牌时，以账号文件为准。
    assert!(stored_token_supersedes_incoming(
        "Bearer opaque-downstream-token",
        &stale
    ));
    assert!(stored_token_supersedes_incoming(
        "Bearer codey-router-token",
        &fresh
    ));
    // 两份凭据都不是可解读的登录令牌时保持原有行为。
    assert!(!stored_token_supersedes_incoming(
        "Bearer opaque-downstream-token",
        "opaque-access-token"
    ));
}

#[tokio::test]
async fn official_upstream_auth_replaces_a_stale_incoming_token_after_relogin() {
    let directory = tempfile::tempdir().unwrap();
    let auth_path = directory.path().join("auth.json");
    let stale = unsigned_access_token(1_000);
    let fresh = unsigned_access_token(2_000);
    std::fs::write(
        &auth_path,
        serde_json::to_vec(&json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": fresh,
                "account_id": "acct-fresh"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let request = HttpRequest {
        method: "POST".to_string(),
        path: "/v1/responses".to_string(),
        headers: vec![
            ("authorization".to_string(), format!("Bearer {stale}")),
            (
                CHATGPT_ACCOUNT_ID_HEADER.to_string(),
                "acct-fresh".to_string(),
            ),
        ],
        body: Vec::new(),
        _body_budget_permit: None,
    };

    let auth_cache = Mutex::new(crate::account_usage::OfficialAuthCaches::default());
    let auth = resolve_official_upstream_auth(
        &request,
        "Bearer codey-router-token",
        &auth_path,
        &auth_cache,
        true,
    )
    .await
    .unwrap();
    assert_eq!(auth.authorization, format!("Bearer {fresh}"));
    assert_eq!(auth.account_id.as_deref(), Some("acct-fresh"));
}

#[tokio::test]
async fn official_upstream_auth_keeps_a_newer_incoming_token() {
    let directory = tempfile::tempdir().unwrap();
    let auth_path = directory.path().join("auth.json");
    let stale = unsigned_access_token(1_000);
    let fresh = unsigned_access_token(2_000);
    std::fs::write(
        &auth_path,
        serde_json::to_vec(&json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": stale,
                "account_id": "acct-stored"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let request = HttpRequest {
        method: "POST".to_string(),
        path: "/v1/responses".to_string(),
        headers: vec![
            ("authorization".to_string(), format!("Bearer {fresh}")),
            (
                CHATGPT_ACCOUNT_ID_HEADER.to_string(),
                "acct-incoming".to_string(),
            ),
        ],
        body: Vec::new(),
        _body_budget_permit: None,
    };

    let auth_cache = Mutex::new(crate::account_usage::OfficialAuthCaches::default());
    let auth = resolve_official_upstream_auth(
        &request,
        "Bearer codey-router-token",
        &auth_path,
        &auth_cache,
        true,
    )
    .await
    .unwrap();
    assert_eq!(auth.authorization, format!("Bearer {fresh}"));
    assert_eq!(auth.account_id.as_deref(), Some("acct-incoming"));
}

#[tokio::test]
async fn idle_official_account_reads_its_own_credential_instead_of_the_codex_login() {
    let directory = tempfile::tempdir().unwrap();
    let auth_path = directory.path().join("acct-idle.json");
    // 非默认账号的凭据文档就是账号记录本身，auth.json 原文位于 auth 字段。
    std::fs::write(
        &auth_path,
        serde_json::to_vec(&serde_json::json!({
            "id": "acct-idle",
            "email": "idle@example.com",
            "planType": "plus",
            "accountId": "acct-idle",
            "addedAt": 2,
            "auth": {
                "auth_mode": "chatgpt",
                "tokens": {
                    "access_token": "idle-access",
                    "account_id": "acct-idle"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let request = HttpRequest {
        method: "POST".to_string(),
        path: "/v1/responses".to_string(),
        headers: vec![
            (
                "authorization".to_string(),
                "Bearer chatgpt-default-oauth".to_string(),
            ),
            (
                CHATGPT_ACCOUNT_ID_HEADER.to_string(),
                "acct-default".to_string(),
            ),
        ],
        body: Vec::new(),
        _body_budget_permit: None,
    };

    let auth_cache = Mutex::new(crate::account_usage::OfficialAuthCaches::default());
    let auth = resolve_official_upstream_auth(
        &request,
        "Bearer codey-router-token",
        &auth_path,
        &auth_cache,
        false,
    )
    .await
    .unwrap();
    assert_eq!(auth.authorization, "Bearer idle-access");
    assert_eq!(auth.account_id.as_deref(), Some("acct-idle"));
}

#[tokio::test]
async fn official_upstream_auth_loads_codex_auth_json_when_codex_uses_the_router_bearer() {
    let directory = tempfile::tempdir().unwrap();
    let auth_path = directory.path().join("auth.json");
    std::fs::write(
        &auth_path,
        r#"{"auth_mode":"chatgpt","tokens":{"access_token":"chatgpt-access","account_id":"acct-9"}}"#,
    )
    .unwrap();
    let request = HttpRequest {
        method: "POST".to_string(),
        path: "/v1/responses".to_string(),
        headers: vec![(
            "authorization".to_string(),
            "Bearer codey-router-token".to_string(),
        )],
        body: Vec::new(),
        _body_budget_permit: None,
    };

    let auth_cache = Mutex::new(crate::account_usage::OfficialAuthCaches::default());
    let auth = resolve_official_upstream_auth(
        &request,
        "Bearer codey-router-token",
        &auth_path,
        &auth_cache,
        true,
    )
    .await
    .unwrap();
    assert_eq!(auth.authorization, "Bearer chatgpt-access");
    assert_eq!(auth.account_id.as_deref(), Some("acct-9"));
}

#[tokio::test]
async fn official_upstream_auth_is_missing_without_oauth_or_auth_json() {
    let request = HttpRequest {
        method: "POST".to_string(),
        path: "/v1/responses".to_string(),
        headers: vec![(
            "authorization".to_string(),
            "Bearer codey-router-token".to_string(),
        )],
        body: Vec::new(),
        _body_budget_permit: None,
    };

    let auth_cache = Mutex::new(crate::account_usage::OfficialAuthCaches::default());
    assert!(
        resolve_official_upstream_auth(
            &request,
            "Bearer codey-router-token",
            Path::new("/missing-auth.json"),
            &auth_cache,
            true,
        )
        .await
        .is_none()
    );
}

#[test]
fn protocol_tokens_are_case_insensitive_without_rewriting_endpoint_paths() {
    assert!(is_hop_by_hop_header("Transfer-Encoding"));
    assert!(!should_forward_incoming_header("ConNection", true));
    assert!(!should_forward_incoming_header("Content-Encoding", true));
    assert!(!should_forward_incoming_header("Content-Type", true));
    assert!(is_sse_content_type("Text/Event-Stream; Charset=UTF-8"));

    let base_url = "https://relay.example/API/V1/Responses?token=private#debug";
    assert_eq!(
        responses_endpoint(base_url).unwrap(),
        "https://relay.example/API/V1/Responses"
    );
    assert_eq!(
        chat_completions_endpoint(base_url).unwrap(),
        "https://relay.example/API/V1/chat/completions"
    );
    assert_eq!(
        anthropic_messages_endpoint(base_url).unwrap(),
        "https://relay.example/API/V1/messages"
    );
}

#[test]
fn router_snapshot_prepares_upstream_url_and_headers() {
    let (mut config, provider_id, model) = router_config("https://relay.example/v1".to_string());
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    config.profiles[0]
        .model_request_headers
        .insert("authorization".into(), "Bearer custom".into());
    config.profiles[0]
        .model_request_headers
        .insert("accept".into(), "application/x-codey-test".into());

    let resolved = RouterSnapshot::from_config(&config)
        .target_for_model(&model_alias(&provider_id, &model))
        .unwrap();
    let headers = resolved.route.upstream_headers.as_ref().unwrap();

    assert_eq!(resolved.protocol, UpstreamProtocol::OpenAiChatCompletions);
    assert_eq!(
        resolved.route.upstream_url.as_ref().unwrap(),
        "https://relay.example/v1/chat/completions"
    );
    assert_eq!(
        headers.get(AUTHORIZATION).unwrap().to_str().unwrap(),
        "Bearer custom"
    );
    assert_eq!(
        headers.get("accept").unwrap().to_str().unwrap(),
        "application/x-codey-test"
    );
}

#[test]
fn route_resolver_keeps_provider_protocol_and_model_selection_explicit() {
    let (mut config, provider_a, model) = router_config("https://responses.example/v1".to_string());
    config.profiles[0].upstream_protocol = crate::config::UPSTREAM_PROTOCOL_OPENAI_RESPONSES.into();

    let mut route_b = config.profiles[0].clone();
    route_b.id = "route-b".into();
    route_b.name = "Chat Relay".into();
    route_b.base_url = "https://chat.example/v1".into();
    route_b.upstream_protocol = crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    route_b.normalize();
    let provider_b = route_b.provider_id().to_string();

    let mut route_c = config.profiles[0].clone();
    route_c.id = "route-c".into();
    route_c.name = "Anthropic Relay".into();
    route_c.base_url = "https://anthropic.example/v1".into();
    route_c.upstream_protocol = crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES.into();
    route_c.normalize();
    let provider_c = route_c.provider_id().to_string();

    config.profiles.extend([route_b, route_c]);
    config
        .selected_models_by_provider
        .insert(provider_b.clone(), vec![model.clone()]);
    config
        .selected_models_by_provider
        .insert(provider_c.clone(), vec![model.clone()]);

    let snapshot = RouterSnapshot::from_config(&config);
    let selections = [
        (
            provider_a.as_str(),
            UpstreamProtocol::OpenAiResponses,
            "https://responses.example/v1/responses",
        ),
        (
            provider_b.as_str(),
            UpstreamProtocol::OpenAiChatCompletions,
            "https://chat.example/v1/chat/completions",
        ),
        (
            provider_c.as_str(),
            UpstreamProtocol::AnthropicMessages,
            "https://anthropic.example/v1/messages",
        ),
    ];

    for (provider_id, protocol, upstream_url) in selections {
        let requested_model = model_alias(provider_id, &model);
        let resolved = snapshot
            .resolve_request(RouteRequest {
                requested_model: &requested_model,
                route_hint: None,
                bound_route: None,
            })
            .unwrap();

        assert_eq!(resolved.provider_id, provider_id);
        assert_eq!(resolved.protocol, protocol);
        assert_eq!(resolved.requested_model, requested_model);
        assert_eq!(resolved.upstream_model, model);
        assert_eq!(resolved.route.upstream_url.as_ref().unwrap(), upstream_url);
    }

    assert!(snapshot.target_for_model(&model).is_err());
}

#[test]
fn protocol_bridge_converts_only_when_the_upstream_protocol_differs() {
    assert_eq!(
        ProtocolBridge::from_upstream_protocol(UpstreamProtocol::OpenAiResponses),
        ProtocolBridge::NativeResponses
    );
    assert_eq!(
        ProtocolBridge::from_upstream_protocol(UpstreamProtocol::OpenAiChatCompletions),
        ProtocolBridge::ResponsesToChatCompletions
    );
    assert_eq!(
        ProtocolBridge::from_upstream_protocol(UpstreamProtocol::AnthropicMessages),
        ProtocolBridge::ResponsesToAnthropicMessages
    );

    let native = ProtocolBridge::NativeResponses
        .convert_responses_body(&json!({
            "model":"provider-model",
            "input":"search",
            "tools":[{"type":"web_search"}]
        }))
        .unwrap();

    assert!(native.is_none());
}

#[test]
fn router_snapshot_rejects_unsafe_saved_headers_without_per_request_parsing() {
    let (mut config, provider_id, model) = router_config("https://relay.example/v1".to_string());
    config.profiles[0]
        .model_request_headers
        .insert("connection".into(), "keep-alive".into());

    let resolved = RouterSnapshot::from_config(&config)
        .target_for_model(&model_alias(&provider_id, &model))
        .unwrap();

    assert!(
        resolved
            .route
            .upstream_headers
            .as_ref()
            .unwrap_err()
            .contains("不允许覆盖")
    );
}

#[test]
fn codey_route_metadata_is_removed_without_dropping_other_turn_metadata() {
    let mut request = HttpRequest {
        method: "POST".into(),
        path: "/v1/responses".into(),
        headers: vec![(
            TURN_METADATA_HEADER.into(),
            json!({ROUTE_METADATA_KEY:"route-a","keep":"header"}).to_string(),
        )],
        body: Vec::new(),
        _body_budget_permit: None,
    };
    let mut body = json!({
        "client_metadata": {
            "x-codex-turn-metadata": json!({
                ROUTE_METADATA_KEY: "route-a",
                "keep": "body"
            }).to_string()
        }
    });

    let (route, body_mutated) = take_codey_route_metadata(&mut request, &mut body, None).unwrap();

    assert_eq!(route.as_deref(), Some("route-a"));
    assert!(body_mutated);
    let header = serde_json::from_str::<Value>(&request.headers[0].1).unwrap();
    assert!(header.get(ROUTE_METADATA_KEY).is_none());
    assert_eq!(header["keep"], "header");
    let nested = serde_json::from_str::<Value>(
        body["client_metadata"][TURN_METADATA_HEADER]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(nested.get(ROUTE_METADATA_KEY).is_none());
    assert_eq!(nested["keep"], "body");
}

#[test]
fn codey_route_metadata_header_only_does_not_mark_the_body_mutated() {
    let mut request = HttpRequest {
        method: "POST".into(),
        path: "/v1/responses".into(),
        headers: vec![(
            TURN_METADATA_HEADER.into(),
            json!({ROUTE_METADATA_KEY:"route-a","keep":"header"}).to_string(),
        )],
        body: Vec::new(),
        _body_budget_permit: None,
    };
    let mut body = json!({
        "model": "gpt-5.4",
        "client_metadata": {
            "keep": "body"
        }
    });

    let (route, body_mutated) = take_codey_route_metadata(&mut request, &mut body, None).unwrap();

    assert_eq!(route.as_deref(), Some("route-a"));
    assert!(!body_mutated);
    assert_eq!(body["client_metadata"]["keep"], "body");
}

#[test]
fn explicit_model_alias_validates_and_strips_conflicting_route_metadata() {
    let (mut config, provider_id, model) = router_config("https://relay.example/v1".into());
    config
        .model_alias_history
        .insert("retired-route/provider-model".into(), model.clone());
    let snapshot = RouterSnapshot::from_config(&config);
    let alias = model_alias(&provider_id, &model);
    let mut request = HttpRequest {
        method: "POST".into(),
        path: "/v1/responses".into(),
        headers: vec![
            (
                TURN_METADATA_HEADER.into(),
                json!({ROUTE_METADATA_KEY:"old-route","keep":"header"}).to_string(),
            ),
            (
                TURN_METADATA_HEADER.into(),
                json!({ROUTE_METADATA_KEY:"another-route","keep":"duplicate"}).to_string(),
            ),
        ],
        body: Vec::new(),
        _body_budget_permit: None,
    };
    let mut body = json!({
        "model":alias,
        "client_metadata": {
            ROUTE_METADATA_KEY:provider_id,
            TURN_METADATA_HEADER: {ROUTE_METADATA_KEY:"replayed-route","keep":"nested"},
            "keep":"body"
        }
    });
    let (hint, mutated) =
        take_codey_route_metadata(&mut request, &mut body, snapshot.active_model_alias(&alias))
            .unwrap();
    assert!(hint.is_none());
    assert!(mutated);
    for (index, (_, value)) in request.headers.iter().enumerate() {
        let value: Value = serde_json::from_str(value).unwrap();
        assert!(value.get(ROUTE_METADATA_KEY).is_none());
        assert_eq!(value["keep"], ["header", "duplicate"][index]);
    }
    assert!(body["client_metadata"].get(ROUTE_METADATA_KEY).is_none());
    assert!(
        body["client_metadata"][TURN_METADATA_HEADER]
            .get(ROUTE_METADATA_KEY)
            .is_none()
    );
    assert_eq!(
        body["client_metadata"][TURN_METADATA_HEADER]["keep"],
        "nested"
    );
    assert_eq!(body["client_metadata"]["keep"], "body");
    let mut decision = crate::route_request_log::RouteDecision::default();
    let selected = snapshot
        .resolve_request_observed(
            RouteRequest {
                requested_model: &alias,
                route_hint: hint.as_deref(),
                bound_route: Some("old-route"),
            },
            Some(&mut decision),
        )
        .unwrap();
    assert_eq!(selected.provider_id, provider_id);
    assert_eq!(
        decision.reason,
        crate::route_request_log::RouteDecisionReason::ExplicitAlias
    );
    assert!(!decision.historical_alias);
    assert!(snapshot.active_model_alias(&model).is_none());
    assert!(
        snapshot
            .active_model_alias("retired-route/provider-model")
            .is_none()
    );
}

#[test]
fn explicit_model_alias_never_bypasses_route_metadata_value_validation() {
    let (config, provider_id, model) = router_config("https://relay.example/v1".into());
    let snapshot = RouterSnapshot::from_config(&config);
    let alias = model_alias(&provider_id, &model);
    for invalid in [
        json!(42),
        json!(null),
        json!(""),
        json!("bad\nroute"),
        json!("a".repeat(257)),
    ] {
        for location in ["header", "direct", "nested_object", "nested_string"] {
            let mut header = json!({ROUTE_METADATA_KEY:"old-route"});
            let mut metadata = json!({ROUTE_METADATA_KEY:provider_id});
            match location {
                "header" => header[ROUTE_METADATA_KEY] = invalid.clone(),
                "direct" => metadata[ROUTE_METADATA_KEY] = invalid.clone(),
                "nested_object" => {
                    metadata[TURN_METADATA_HEADER] = json!({ROUTE_METADATA_KEY:invalid})
                }
                "nested_string" => {
                    metadata[TURN_METADATA_HEADER] =
                        json!({ROUTE_METADATA_KEY:invalid}).to_string().into()
                }
                _ => unreachable!(),
            }
            let mut request = HttpRequest {
                method: "POST".into(),
                path: "/v1/responses".into(),
                headers: vec![(TURN_METADATA_HEADER.into(), header.to_string())],
                body: Vec::new(),
                _body_budget_permit: None,
            };
            let mut body = json!({"model":alias,"client_metadata":metadata});
            assert!(
                take_codey_route_metadata(
                    &mut request,
                    &mut body,
                    snapshot.active_model_alias(&alias),
                )
                .is_err(),
                "accepted invalid {location}: {invalid}"
            );
        }
    }
}

#[tokio::test]
async fn route_metadata_conflicts_still_reject_raw_historical_and_default_models() {
    let (mut config, provider_id, model) = router_config("http://127.0.0.1:1/v1".into());
    config.default_model = model_alias(&provider_id, &model);
    config
        .model_alias_history
        .insert("retired-route/provider-model".into(), model.clone());
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let client = test_http_client_builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    for requested_model in [
        Some(model.as_str()),
        Some("retired-route/provider-model"),
        None,
    ] {
        let mut body =
            json!({"input":"continue", "client_metadata":{ROUTE_METADATA_KEY:provider_id}});
        if let Some(requested_model) = requested_model {
            body["model"] = requested_model.into();
        }
        for path in ["responses", "images/generations", "images/edits"] {
            let response = client
                .post(format!("{}/{path}", endpoint.base_url))
                .bearer_auth(&endpoint.token)
                .header(
                    TURN_METADATA_HEADER,
                    json!({ROUTE_METADATA_KEY:"old-route"}).to_string(),
                )
                .json(&body)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
            assert_eq!(
                response.json::<Value>().await.unwrap()["error"]["code"],
                "route_metadata_invalid"
            );
        }
    }
    router.stop().await.unwrap();
}

#[tokio::test]
async fn explicit_route_switch_ignores_replayed_metadata_for_http_and_websocket() {
    for websocket in [false, true] {
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = upstream.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            let mut captured = Vec::new();
            for sequence in 0..3 {
                let (mut stream, _) = upstream.accept().await.unwrap();
                let request = read_http_request(&mut stream).await.unwrap();
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                write_json_response(
                    &mut stream,
                    200,
                    &json!({
                        "id":format!("resp-switch-{sequence}"), "object":"response",
                        "status":"completed", "model":body["model"], "output":[]
                    }),
                )
                .await
                .unwrap();
                captured.push((request.path, body));
            }
            captured
        });
        let (mut config, provider_a, model) = router_config(format!("http://{address}/a/v1"));
        let mut route_b = config.profiles[0].clone();
        route_b.id = "route-b".into();
        route_b.base_url = format!("http://{address}/b/v1");
        config.profiles.push(route_b);
        config
            .selected_models_by_provider
            .insert("route-b".into(), vec![model.clone()]);
        let router = LocalRouter::start(&config).await.unwrap();
        let endpoint = router.endpoint();
        let header = json!({ROUTE_METADATA_KEY:provider_a,"keep":"header"}).to_string();
        let mut socket = if websocket {
            Some(
                connect_router_websocket_with_headers(
                    &endpoint,
                    &[
                        (TURN_METADATA_HEADER, &header),
                        ("thread-id", "switching-thread"),
                    ],
                )
                .await,
            )
        } else {
            None
        };
        let client = test_http_client_builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        for provider in [&provider_a, "route-b", &provider_a] {
            let mut body = json!({
                "model":model_alias(provider, &model), "input":"complete portable context",
                "client_metadata":{
                    ROUTE_METADATA_KEY:"route-b", "keep":"body",
                    TURN_METADATA_HEADER:json!({ROUTE_METADATA_KEY:provider_a,"keep":"nested"}).to_string()
                }
            });
            if let Some(socket) = socket.as_mut() {
                body["type"] = "response.create".into();
                socket
                    .send(WebSocketMessage::Text(body.to_string().into()))
                    .await
                    .unwrap();
                loop {
                    let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
                        .await
                        .unwrap()
                        .unwrap()
                        .unwrap();
                    let WebSocketMessage::Text(text) = message else {
                        continue;
                    };
                    let event: Value = serde_json::from_str(text.as_str()).unwrap();
                    if responses_event_is_terminal(&event) {
                        assert_eq!(event["type"], "response.completed", "{event}");
                        break;
                    }
                }
            } else {
                let response = client
                    .post(format!("{}/responses", endpoint.base_url))
                    .bearer_auth(&endpoint.token)
                    .header("thread-id", "switching-thread")
                    .header(TURN_METADATA_HEADER, &header)
                    .json(&body)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.status(), reqwest::StatusCode::OK);
            }
        }
        if let Some(mut socket) = socket {
            socket.close(None).await.unwrap();
        }
        let captured = tokio::time::timeout(Duration::from_secs(5), upstream_task)
            .await
            .unwrap()
            .unwrap();
        for ((path, body), expected) in
            captured
                .iter()
                .zip(["/a/v1/responses", "/b/v1/responses", "/a/v1/responses"])
        {
            assert_eq!(path, expected);
            assert_eq!(body["model"], model);
            assert_eq!(body["client_metadata"]["keep"], "body");
            assert!(body["client_metadata"].get(ROUTE_METADATA_KEY).is_none());
            let nested: Value = serde_json::from_str(
                body["client_metadata"][TURN_METADATA_HEADER]
                    .as_str()
                    .unwrap(),
            )
            .unwrap();
            assert!(nested.get(ROUTE_METADATA_KEY).is_none());
            assert_eq!(nested["keep"], "nested");
        }
        router.stop().await.unwrap();
    }
}

#[test]
fn native_responses_passthrough_skips_reserialize_when_unmodified() {
    assert!(should_passthrough_native_responses(
        ProtocolBridge::NativeResponses,
        "gpt-5.4",
        "gpt-5.4",
        false,
    ));
    assert!(!should_passthrough_native_responses(
        ProtocolBridge::NativeResponses,
        "alias/gpt-5.4",
        "gpt-5.4",
        false,
    ));
    assert!(!should_passthrough_native_responses(
        ProtocolBridge::NativeResponses,
        "gpt-5.4",
        "gpt-5.4",
        true,
    ));
    assert!(!should_passthrough_native_responses(
        ProtocolBridge::ResponsesToChatCompletions,
        "gpt-5.4",
        "gpt-5.4",
        false,
    ));
}

#[test]
fn codey_synthetic_previous_response_ids_are_not_forwardable() {
    assert!(is_codey_synthetic_response_id("resp_codey_local"));
    assert!(is_codey_synthetic_response_id(" resp_codey_local "));
    assert!(!is_codey_synthetic_response_id("resp_real_upstream"));
    assert!(!is_codey_synthetic_response_id("resp-1"));

    let synthetic = json!({
        "model": "gpt-5.4",
        "input": "continue",
        "previous_response_id": "resp_codey_wrapped",
    });
    assert!(has_codey_synthetic_previous_response_id(&synthetic));
    assert_eq!(synthetic["previous_response_id"], "resp_codey_wrapped");

    let upstream = json!({
        "model": "gpt-5.4",
        "input": "continue",
        "previous_response_id": "resp_upstream",
    });
    assert!(!has_codey_synthetic_previous_response_id(&upstream));
    assert_eq!(upstream["previous_response_id"], "resp_upstream");
}

#[test]
fn adapted_websocket_continuation_reuses_the_previous_response_context() {
    let mut history = AdaptedResponsesHistory::default();
    let mut first = json!({"input":"hello"});
    assert!(!history.prepare(&mut first).unwrap());
    let first_output = vec![json!({
        "type":"function_call",
        "call_id":"call-1",
        "name":"lookup",
        "arguments":"{}"
    })];
    history.remember("resp_codey_first", &first_output).unwrap();

    let tool_output = json!({
        "type":"function_call_output",
        "call_id":"call-1",
        "output":"done"
    });
    let mut continuation = json!({
        "model":"provider-model",
        "input":[tool_output],
        "previous_response_id":"resp_codey_first"
    });
    assert!(history.prepare(&mut continuation).unwrap());
    assert!(continuation.get("previous_response_id").is_none());
    assert_eq!(
        continuation["input"],
        json!(["hello", first_output[0].clone(), tool_output])
    );
    let converted = responses_to_chat_completions_body(&continuation).unwrap();
    assert_eq!(converted["messages"][0]["content"], "hello");
    assert_eq!(converted["messages"][1]["tool_calls"][0]["id"], "call-1");
    assert_eq!(converted["messages"][2]["tool_call_id"], "call-1");
}

#[test]
fn chat_reasoning_content_round_trips_through_tool_history() {
    for reasoning in ["", "先读取文件。\nThen check 🙂"] {
        for text in [Value::Null, json!("checking")] {
            for tools in [false, true] {
                let mut message = json!({
                    "role":"assistant", "content":text, "reasoning_content":reasoning,
                });
                if tools {
                    message["tool_calls"] = json!([
                        {"id":"call-1","type":"function","function":{"name":"lookup","arguments":"{}"}},
                        {"id":"call-2","type":"function","function":{"name":"lookup","arguments":"{}"}}
                    ]);
                }
                let direct = responses_to_chat_completions_body(&json!({
                    "model":"provider-model", "input":[message.clone()],
                }))
                .unwrap();
                assert_eq!(direct["messages"][0], message);
                let response = chat_completion_to_responses_body(
                    json!({
                        "choices":[{"message":message,"finish_reason":"stop"}]
                    }),
                    "provider-model",
                )
                .unwrap();
                assert_eq!(response["output"][0]["type"], "reasoning");
                assert_eq!(response["output"][0]["content"][0]["text"], reasoning);
                assert_eq!(response["output_text"], text.as_str().unwrap_or_default());

                let mut history = AdaptedResponsesHistory::default();
                history.prepare(&mut json!({"input":"inspect"})).unwrap();
                history
                    .remember(
                        "resp_codey_reasoning",
                        response["output"].as_array().unwrap(),
                    )
                    .unwrap();
                let followup = if tools {
                    json!([
                        {"type":"function_call_output","call_id":"call-1","output":"one"},
                        {"type":"function_call_output","call_id":"call-2","output":"two"}
                    ])
                } else {
                    json!([{"role":"user","content":"continue"}])
                };
                let mut next = json!({
                    "model":"provider-model", "previous_response_id":"resp_codey_reasoning",
                    "input":followup,
                });
                assert!(history.prepare(&mut next).unwrap());
                // The expanded input is also the full-history HTTP/reconnect representation.
                let converted = responses_to_chat_completions_body(&next).unwrap();
                let assistant = &converted["messages"][1];
                assert_eq!(assistant["reasoning_content"], reasoning);
                assert_eq!(assistant["content"], text);
                if tools {
                    assert_eq!(assistant["tool_calls"].as_array().unwrap().len(), 2);
                    assert_eq!(converted["messages"][2]["tool_call_id"], "call-1");
                    assert_eq!(converted["messages"][3]["tool_call_id"], "call-2");
                }
                assert!(converted["messages"][0].get("reasoning_content").is_none());
                assert!(converted["messages"][2].get("reasoning_content").is_none());
            }
        }
    }
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"先读取\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"文件。\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let chat = parse_chat_completion_sse_bytes(sse.as_bytes(), "provider-model").unwrap();
    assert_eq!(
        chat["choices"][0]["message"]["reasoning_content"],
        "先读取文件。"
    );
    let response = chat_completion_to_responses_body(chat, "provider-model").unwrap();
    let converted = responses_to_chat_completions_body(&json!({
        "model":"provider-model", "input":response["output"],
    }))
    .unwrap();
    assert_eq!(
        converted["messages"][0]["reasoning_content"],
        "先读取文件。"
    );
    assert_eq!(converted["messages"][0]["content"], "done");
}

#[test]
fn native_responses_rewrite_preserves_large_raw_fields() {
    let original = br#"{
        "model" : "route-a/gpt-5.4",
        "input" : [ { "role" : "user", "content" : "keep raw spacing" } ],
        "client_metadata" : {"codey_route":"route-a","keep":"yes"},
        "tools" : [ { "type" : "function", "name" : "lookup" } ]
    }"#;
    let updated = json!({
        "model":"gpt-5.4",
        "input":[{"role":"user","content":"keep raw spacing"}],
        "client_metadata":{"keep":"yes"},
        "tools":[{"type":"function","name":"lookup"}],
    });

    let rewritten = rewrite_native_responses_encoded_body(original, &updated).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&rewritten).unwrap(),
        updated
    );
    let rewritten = String::from_utf8(rewritten).unwrap();
    assert!(rewritten.contains(r#"[ { "role" : "user", "content" : "keep raw spacing" } ]"#));
    assert!(rewritten.contains(r#"[ { "type" : "function", "name" : "lookup" } ]"#));
    assert!(!rewritten.contains(ROUTE_METADATA_KEY));
}

#[test]
fn native_responses_rewrite_adds_a_defaulted_model_and_can_remove_metadata() {
    let original =
        br#"{"input":"hello","previous_response_id":"resp_codey_old","client_metadata":{"codey_route":"route-a"}}"#;
    let updated = json!({"model":"gpt-5.6-sol","input":"hello"});

    let rewritten = rewrite_native_responses_encoded_body(original, &updated).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&rewritten).unwrap(),
        updated
    );
    assert!(
        !String::from_utf8(rewritten)
            .unwrap()
            .contains(ROUTE_METADATA_KEY)
    );
}

#[test]
fn native_responses_rewrite_can_update_previous_response_id() {
    let original = br#"{"model":"gpt-5.4","input":"hello"}"#;
    let updated = json!({
        "model":"gpt-5.4",
        "input":"hello",
        "previous_response_id":"resp_upstream",
    });

    let rewritten = rewrite_native_responses_encoded_body(original, &updated).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&rewritten).unwrap(),
        updated
    );
}

#[test]
fn native_responses_rewrite_adds_output_limit_without_reencoding_history() {
    let original = br#"{"model":"claude-opus-5","input": [ {"role":"user","content":"raw"} ]}"#;
    let updated = json!({
        "model":"claude-opus-5",
        "input":[{"role":"user","content":"raw"}],
        "max_output_tokens":64_000,
    });

    let rewritten = rewrite_native_responses_encoded_body(original, &updated).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&rewritten).unwrap(),
        updated
    );
    assert!(
        String::from_utf8(rewritten)
            .unwrap()
            .contains(r#"[ {"role":"user","content":"raw"} ]"#)
    );
}

#[tokio::test]
async fn large_upstream_body_serializes_off_the_async_thread_with_its_budget() {
    let budget = Arc::new(Semaphore::new(REQUEST_BODY_BUDGET_PERMITS));
    let mut permit = acquire_request_body_budget(&budget, REQUEST_JSON_OFFLOAD_BYTES).unwrap();
    assert!(request_budget_covers(
        permit.as_ref(),
        REQUEST_JSON_OFFLOAD_BYTES
    ));
    let held = permit.as_ref().unwrap().num_permits();
    let small = acquire_request_body_budget(&budget, 1024).unwrap();
    assert!(!request_budget_covers(
        small.as_ref(),
        REQUEST_JSON_OFFLOAD_BYTES
    ));
    assert!(!request_budget_covers(None, REQUEST_JSON_OFFLOAD_BYTES));

    let body = json!({"input":"x".repeat(REQUEST_JSON_OFFLOAD_BYTES)});
    let mut request = HttpRequest {
        method: "POST".into(),
        path: "/v1/responses".into(),
        headers: Vec::new(),
        body: Vec::new(),
        _body_budget_permit: permit.take(),
    };
    let encoded = RequestEncoding {
        bridge: ProtocolBridge::ResponsesToChatCompletions,
        requested_model: "m",
        upstream_model: "m",
        body_mutated: true,
    }
    .encode(&mut request, body.clone(), None, None)
    .await
    .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&encoded.body).unwrap(),
        body
    );
    let retained = encoded.admission.as_ref().unwrap().num_permits();
    assert!(retained < held);
    assert_eq!(
        retained,
        encoded.body.len().div_ceil(REQUEST_BODY_BUDGET_UNIT_BYTES)
    );
}

#[test]
fn responses_endpoint_reuses_explicit_responses_url() {
    assert_eq!(
        responses_endpoint("https://relay.example/v1/responses").unwrap(),
        "https://relay.example/v1/responses"
    );
    assert_eq!(
        responses_endpoint("https://relay.example/v1").unwrap(),
        "https://relay.example/v1/responses"
    );
    assert_eq!(
        responses_compact_endpoint("https://relay.example/v1/responses").unwrap(),
        "https://relay.example/v1/responses/compact"
    );
    assert_eq!(
        responses_compact_endpoint("https://relay.example/v1").unwrap(),
        "https://relay.example/v1/responses/compact"
    );
    assert_eq!(
        image_generation_endpoint("https://relay.example/v1/responses").unwrap(),
        "https://relay.example/v1/images/generations"
    );
    assert_eq!(
        image_generation_endpoint("https://relay.example/v1/chat/completions").unwrap(),
        "https://relay.example/v1/images/generations"
    );
}

#[test]
fn chat_completions_endpoint_accepts_root_version_and_explicit_paths() {
    assert_eq!(
        chat_completions_endpoint("https://relay.example").unwrap(),
        "https://relay.example/v1/chat/completions"
    );
    assert_eq!(
        chat_completions_endpoint("https://relay.example/v1").unwrap(),
        "https://relay.example/v1/chat/completions"
    );
    assert_eq!(
        chat_completions_endpoint("https://relay.example/v1/responses").unwrap(),
        "https://relay.example/v1/chat/completions"
    );
    assert_eq!(
        chat_completions_endpoint("https://relay.example/v1/chat/completions").unwrap(),
        "https://relay.example/v1/chat/completions"
    );
}

#[test]
fn anthropic_messages_endpoint_accepts_root_version_and_explicit_paths() {
    assert_eq!(
        anthropic_messages_endpoint("https://api.anthropic.com").unwrap(),
        "https://api.anthropic.com/v1/messages"
    );
    assert_eq!(
        anthropic_messages_endpoint("https://relay.example/v1").unwrap(),
        "https://relay.example/v1/messages"
    );
    assert_eq!(
        anthropic_messages_endpoint("https://relay.example/v1/responses").unwrap(),
        "https://relay.example/v1/messages"
    );
    assert_eq!(
        anthropic_messages_endpoint("https://relay.example/v1/messages").unwrap(),
        "https://relay.example/v1/messages"
    );
}

#[test]
fn responses_request_converts_messages_tools_images_and_structured_output_to_chat() {
    let chat = responses_to_chat_completions_body(&json!({
        "model": "provider-model",
        "instructions": "Be concise",
        "input": [
            {
                "type": "message",
                "role": "user",
                "content": [
                    {"type":"input_text","text":"inspect"},
                    {"type":"input_image","image_url":"https://example.invalid/a.png","detail":"low"}
                ]
            },
            {"type":"function_call","call_id":"call-1","name":"lookup","arguments":"{\"q\":1}"},
            {"type":"function_call_output","call_id":"call-1","output":"done"}
        ],
        "tools": [{
            "type": "function",
            "name": "lookup",
            "description": "lookup data",
            "parameters": {"type":"object"},
            "strict": true
        }],
        "tool_choice": {"type":"function","name":"lookup"},
        "parallel_tool_calls": true,
        "reasoning": {"effort":"high"},
        "text": {"format": {
            "type": "json_schema",
            "name": "answer",
            "schema": {"type":"object"},
            "strict": true
        }},
        "stream": true
    }))
    .unwrap();

    assert_eq!(chat["model"], "provider-model");
    assert_eq!(chat["messages"][0]["role"], "system");
    assert_eq!(chat["messages"][1]["content"][1]["type"], "image_url");
    assert_eq!(chat["messages"][2]["tool_calls"][0]["id"], "call-1");
    assert_eq!(chat["messages"][3]["tool_call_id"], "call-1");
    assert_eq!(chat["tools"][0]["function"]["name"], "lookup");
    assert_eq!(chat["tool_choice"]["function"]["name"], "lookup");
    assert_eq!(chat["reasoning_effort"], "high");
    assert_eq!(chat["response_format"]["type"], "json_schema");
    assert_eq!(chat["response_format"]["json_schema"]["name"], "answer");
    assert_eq!(chat["stream_options"]["include_usage"], true);
}

#[test]
fn responses_tool_output_images_remain_visible_in_fallback_protocols() {
    let body = json!({
        "model":"provider-model",
        "input":[
            {"type":"function_call","call_id":"call-1","name":"inspect","arguments":"{}"},
            {
                "type":"function_call_output",
                "call_id":"call-1",
                "output":[
                    {"type":"input_text","text":"rendered image:"},
                    {"type":"input_image","image_url":"data:image/png;base64,aGVsbG8="}
                ]
            }
        ],
        "tools":[{
            "type":"function",
            "name":"inspect",
            "parameters":{"type":"object"}
        }]
    });

    let chat = responses_to_chat_completions_body(&body).unwrap();
    assert_eq!(chat["messages"][1]["role"], "tool");
    assert_eq!(chat["messages"][1]["content"], "rendered image:");
    assert_eq!(chat["messages"][2]["role"], "user");
    assert_eq!(chat["messages"][2]["content"][0]["type"], "image_url");
    assert_eq!(
        chat["messages"][2]["content"][0]["image_url"]["url"],
        "data:image/png;base64,aGVsbG8="
    );

    let anthropic = responses_to_anthropic_messages_body(&body).unwrap();
    assert_eq!(anthropic["messages"][1]["role"], "user");
    assert_eq!(
        anthropic["messages"][1]["content"][0]["type"],
        "tool_result"
    );
    assert_eq!(
        anthropic["messages"][1]["content"][0]["tool_use_id"],
        "call-1"
    );
    assert_eq!(
        anthropic["messages"][1]["content"][0]["content"][0],
        json!({"type":"text","text":"rendered image:"})
    );
    assert_eq!(
        anthropic["messages"][1]["content"][0]["content"][1]["type"],
        "image"
    );
    assert_eq!(
        anthropic["messages"][1]["content"][0]["content"][1]["source"]["data"],
        "aGVsbG8="
    );
}

#[test]
fn responses_image_detail_original_is_downgraded_for_adapted_protocols() {
    let body = json!({
        "model":"provider-model",
        "input":[
            {
                "type":"message",
                "role":"user",
                "content":[
                    {"type":"input_text","text":"inspect"},
                    {
                        "type":"input_image",
                        "image_url":"https://example.invalid/a.png",
                        "detail":"original"
                    }
                ]
            }
        ]
    });

    let chat = responses_to_chat_completions_body(&body).unwrap();
    assert_eq!(
        chat["messages"][0]["content"][1]["image_url"]["detail"],
        "high"
    );
    assert_eq!(
        chat["messages"][0]["content"][1]["image_url"]["url"],
        "https://example.invalid/a.png"
    );

    // Anthropic Messages 复用同一套归一化，同样不会把原图请求整条拒绝。
    assert!(responses_to_anthropic_messages_body(&body).is_ok());

    let unknown = json!({
        "type":"input_image",
        "image_url":"https://example.invalid/a.png",
        "detail":"ultra"
    });
    assert!(responses_image_url_to_chat_image_url(unknown.as_object().unwrap()).is_err());

    // 内层 image_url 对象自带 original 时也必须归一，否则会原样透传给上游。
    let nested = json!({
        "type":"input_image",
        "image_url":{"url":"https://example.invalid/b.png","detail":"original"}
    });
    assert_eq!(
        responses_image_url_to_chat_image_url(nested.as_object().unwrap()).unwrap()["detail"],
        "high"
    );
    let nested_invalid = json!({
        "type":"input_image",
        "image_url":{"url":"https://example.invalid/b.png","detail":"ultra"}
    });
    assert!(responses_image_url_to_chat_image_url(nested_invalid.as_object().unwrap()).is_err());

    // 内层已声明 detail 时保持它，外层只作为缺省补充，与转换前的行为一致。
    let conflict = json!({
        "type":"input_image",
        "image_url":{"url":"https://example.invalid/c.png","detail":"low"},
        "detail":"original"
    });
    let converted = responses_image_url_to_chat_image_url(conflict.as_object().unwrap()).unwrap();
    assert_eq!(converted["detail"], "low");
    assert_eq!(converted["url"], "https://example.invalid/c.png");
}

#[test]
fn parallel_tool_output_images_do_not_split_tool_result_groups() {
    let body = json!({
        "model":"provider-model",
        "input":[
            {"type":"function_call","call_id":"call-1","name":"inspect","arguments":"{}"},
            {"type":"function_call","call_id":"call-2","name":"inspect","arguments":"{}"},
            {"type":"function_call_output","call_id":"call-1","output":[
                {"type":"input_text","text":"first"},
                {"type":"input_image","image_url":"data:image/png;base64,aGVsbG8="}
            ]},
            {"type":"function_call_output","call_id":"call-2","output":[
                {"type":"input_text","text":"second"},
                {"type":"input_image","image_url":"data:image/png;base64,d29ybGQ="}
            ]},
            {"type":"message","role":"user","content":[{"type":"input_text","text":"continue"}]}
        ],
        "tools":[{
            "type":"function",
            "name":"inspect",
            "parameters":{"type":"object"}
        }]
    });

    let chat = responses_to_chat_completions_body(&body).unwrap();
    let messages = chat["messages"].as_array().unwrap();
    // 并行工具调用的结果必须连续出现，图片放在本轮工具结果之后。
    assert_eq!(messages[0]["role"], "assistant");
    assert_eq!(messages[0]["tool_calls"].as_array().unwrap().len(), 2);
    assert_eq!(messages[1]["role"], "tool");
    assert_eq!(messages[1]["tool_call_id"], "call-1");
    assert_eq!(messages[2]["role"], "tool");
    assert_eq!(messages[2]["tool_call_id"], "call-2");
    let image_messages = messages[3..5]
        .iter()
        .map(|message| {
            assert_eq!(message["role"], "user");
            message["content"][0]["image_url"]["url"].as_str().unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        image_messages,
        vec![
            "data:image/png;base64,aGVsbG8=",
            "data:image/png;base64,d29ybGQ="
        ]
    );
    // 后续真实用户消息仍排在图片之后。
    assert_eq!(messages[5]["role"], "user");
    assert_eq!(messages[5]["content"][0]["text"], "continue");
    assert_eq!(messages.len(), 6);

    let anthropic = responses_to_anthropic_messages_body(&body).unwrap();
    let messages = anthropic["messages"].as_array().unwrap();
    assert_eq!(messages[0]["content"][0]["type"], "tool_use");
    let result = messages[1]["content"].as_array().unwrap();
    assert_eq!(result.len(), 3);
    assert_eq!(result[0]["type"], "tool_result");
    assert_eq!(result[0]["tool_use_id"], "call-1");
    assert_eq!(
        result[0]["content"][0],
        json!({"type":"text","text":"first"})
    );
    assert_eq!(result[0]["content"][1]["type"], "image");
    assert_eq!(result[0]["content"][1]["source"]["data"], "aGVsbG8=");
    assert_eq!(result[1]["type"], "tool_result");
    assert_eq!(result[1]["tool_use_id"], "call-2");
    assert_eq!(
        result[1]["content"][0],
        json!({"type":"text","text":"second"})
    );
    assert_eq!(result[1]["content"][1]["type"], "image");
    assert_eq!(result[1]["content"][1]["source"]["data"], "d29ybGQ=");
    assert_eq!(result[2]["type"], "text");
    assert_eq!(result[2]["text"], "continue");
    assert_eq!(messages.len(), 2);
}

#[test]
fn client_tool_outputs_without_call_id_convert_to_user_messages_in_adapted_protocols() {
    let body = json!({
        "model": "provider-model",
        "input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hello"}]},
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "done"}]},
            {
                "type": "function_call_output",
                "id": "fco_open_page",
                "name": "codex_apps_open_page",
                "namespace": "agent",
                "output": "{\"page_id\":null}"
            },
            {
                "type": "function_call_output",
                "id": "fco_selected_page",
                "name": "codex_apps_selected_page_part_1_of_1",
                "namespace": "agent",
                "output": "Companion Page snapshot part 1 of 1:\n{\"page_id\":null,\"document_view\":null}"
            },
            {
                "type": "custom_tool_call_output",
                "call_id": "",
                "name": "send_message_to_thread",
                "output": [
                    {"type": "input_text", "text": "thread note"},
                    {"type": "input_image", "image_url": "data:image/png;base64,aGVsbG8=", "detail": "original"}
                ]
            },
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "next question"}]}
        ]
    });

    let chat = responses_to_chat_completions_body(&body).unwrap();
    let chat_messages = chat["messages"].as_array().unwrap();
    assert_eq!(chat_messages.len(), 6);
    assert_eq!(chat_messages[2]["role"], "user");
    assert_eq!(
        chat_messages[2]["content"],
        "[agent.codex_apps_open_page]\n{\"page_id\":null}"
    );
    assert_eq!(chat_messages[3]["role"], "user");
    assert_eq!(
        chat_messages[3]["content"],
        "[agent.codex_apps_selected_page_part_1_of_1]\nCompanion Page snapshot part 1 of 1:\n{\"page_id\":null,\"document_view\":null}"
    );
    assert_eq!(chat_messages[4]["role"], "user");
    assert_eq!(
        chat_messages[4]["content"][0],
        json!({"type": "text", "text": "[send_message_to_thread]\nthread note"})
    );
    assert_eq!(chat_messages[4]["content"][1]["type"], "image_url");
    assert_eq!(
        chat_messages[4]["content"][1]["image_url"]["detail"],
        "high"
    );
    assert_eq!(chat_messages[5]["role"], "user");
    assert_eq!(chat_messages[5]["content"][0]["text"], "next question");
    assert!(
        chat_messages
            .iter()
            .all(|message| message["role"] != "tool"),
        "unpaired client tool outputs must not emit orphan tool messages: {chat_messages:?}"
    );

    let anthropic = responses_to_anthropic_messages_body(&body).unwrap();
    let anthropic_messages = anthropic["messages"].as_array().unwrap();
    assert_eq!(anthropic_messages.len(), 3);
    assert_eq!(anthropic_messages[2]["role"], "user");
    let blocks = anthropic_messages[2]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 5);
    assert_eq!(blocks[0]["type"], "text");
    assert_eq!(
        blocks[0]["text"],
        "[agent.codex_apps_open_page]\n{\"page_id\":null}"
    );
    assert_eq!(blocks[1]["type"], "text");
    assert_eq!(
        blocks[1]["text"],
        "[agent.codex_apps_selected_page_part_1_of_1]\nCompanion Page snapshot part 1 of 1:\n{\"page_id\":null,\"document_view\":null}"
    );
    assert_eq!(blocks[2]["type"], "text");
    assert_eq!(blocks[2]["text"], "[send_message_to_thread]\nthread note");
    assert_eq!(blocks[3]["type"], "image");
    assert_eq!(blocks[3]["source"]["data"], "aGVsbG8=");
    assert_eq!(blocks[4]["type"], "text");
    assert_eq!(blocks[4]["text"], "next question");
    assert!(
        blocks.iter().all(|block| block["type"] != "tool_result"),
        "unpaired client tool outputs must not emit orphan tool_result blocks: {blocks:?}"
    );
}

#[test]
fn client_tool_outputs_without_call_id_do_not_split_tool_result_groups() {
    let body = json!({
        "model": "provider-model",
        "input": [
            {"type": "function_call", "call_id": "call-1", "name": "inspect", "arguments": "{}"},
            {"type": "function_call", "call_id": "call-2", "name": "inspect", "arguments": "{}"},
            {
                "type": "function_call_output",
                "name": "codex_apps_open_page",
                "namespace": "agent",
                "output": "{\"page_id\":null}"
            },
            {"type": "function_call_output", "call_id": "call-1", "output": "first"},
            {
                "type": "function_call_output",
                "call_id": null,
                "name": "codex_apps_selected_page_part_1_of_1",
                "namespace": ["agent"],
                "output": "snapshot"
            },
            {"type": "function_call_output", "call_id": "call-2", "output": "second"},
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "continue"}]}
        ],
        "tools": [{
            "type": "function",
            "name": "inspect",
            "parameters": {"type": "object"}
        }]
    });

    let chat = responses_to_chat_completions_body(&body).unwrap();
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 6);
    assert_eq!(messages[0]["role"], "assistant");
    assert_eq!(messages[1]["role"], "tool");
    assert_eq!(messages[1]["tool_call_id"], "call-1");
    assert_eq!(messages[2]["role"], "tool");
    assert_eq!(messages[2]["tool_call_id"], "call-2");
    assert_eq!(messages[3]["role"], "user");
    assert_eq!(
        messages[3]["content"],
        "[agent.codex_apps_open_page]\n{\"page_id\":null}"
    );
    assert_eq!(messages[4]["role"], "user");
    assert_eq!(
        messages[4]["content"],
        "[agent.codex_apps_selected_page_part_1_of_1]\nsnapshot"
    );
    assert_eq!(messages[5]["role"], "user");
    assert_eq!(messages[5]["content"][0]["text"], "continue");

    let anthropic = responses_to_anthropic_messages_body(&body).unwrap();
    let messages = anthropic["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    let blocks = messages[1]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 5);
    assert_eq!(blocks[0]["type"], "tool_result");
    assert_eq!(blocks[0]["tool_use_id"], "call-1");
    assert_eq!(blocks[1]["type"], "tool_result");
    assert_eq!(blocks[1]["tool_use_id"], "call-2");
    assert_eq!(
        blocks[2]["text"],
        "[agent.codex_apps_open_page]\n{\"page_id\":null}"
    );
    assert_eq!(
        blocks[3]["text"],
        "[agent.codex_apps_selected_page_part_1_of_1]\nsnapshot"
    );
    assert_eq!(blocks[4]["text"], "continue");
}

#[test]
fn tool_output_validation_still_rejects_invalid_call_ids_and_unportable_payloads() {
    let tool_message_missing_id = json!({
        "model": "provider-model",
        "input": [{"role": "tool", "content": "done"}]
    });
    assert!(
        responses_to_anthropic_messages_body(&tool_message_missing_id)
            .unwrap_err()
            .to_string()
            .contains("tool message 缺少 call_id")
    );

    let non_string_call_id = json!({
        "model": "provider-model",
        "input": [{"type": "function_call_output", "call_id": 123, "output": "done"}]
    });
    assert!(
        responses_to_chat_completions_body(&non_string_call_id)
            .unwrap_err()
            .to_string()
            .contains("function_call_output.call_id 必须是字符串")
    );

    let unportable_compaction = json!({
        "model": "provider-model",
        "input": [{
            "type": "function_call_output",
            "name": "codex_apps_open_page",
            "output": [{"type": "compaction", "encrypted_content": "opaque"}]
        }]
    });
    assert!(
        responses_to_anthropic_messages_body(&unportable_compaction)
            .unwrap_err()
            .to_string()
            .contains("context_not_portable")
    );
}

#[test]
fn configured_duplicate_function_tools_are_deduplicated_without_merging_conflicts() {
    let string_lookup = json!({
        "type":"function",
        "name":"lookup",
        "description":"lookup data",
        "parameters":{"type":"object","properties":{"id":{"type":"string"}}},
        "strict":true
    });
    let number_lookup = json!({
        "type":"function",
        "name":"lookup",
        "description":"lookup data",
        "parameters":{"type":"object","properties":{"id":{"type":"number"}}},
        "strict":true
    });
    let body = json!({
        "model":"provider-model",
        "input":"hello",
        "tools":[string_lookup.clone(), string_lookup, number_lookup]
    });

    let chat = responses_to_chat_completions_body(&body).unwrap();
    let anthropic = responses_to_anthropic_messages_body(&body).unwrap();

    assert_eq!(chat["tools"].as_array().unwrap().len(), 2);
    assert_eq!(anthropic["tools"].as_array().unwrap().len(), 2);
    assert_eq!(
        chat["tools"][0]["function"]["parameters"]["properties"]["id"]["type"],
        "string"
    );
    assert_eq!(
        chat["tools"][1]["function"]["parameters"]["properties"]["id"]["type"],
        "number"
    );
}

#[test]
fn additional_tools_are_merged_without_becoming_chat_or_anthropic_messages() {
    let body = json!({
        "model":"provider-model",
        "tools":[{
            "type":"function",
            "name":"always_available",
            "parameters":{"type":"object","properties":{}}
        }],
        "input":[
            {"type":"message","role":"user","content":"hello"},
            {
                "type":"additional_tools",
                "role":"developer",
                "tools":[{
                    "type":"function",
                    "name":"loaded_later",
                    "description":"Loaded at this point in the Responses input",
                    "parameters":{"type":"object","properties":{"q":{"type":"string"}}}
                }]
            }
        ]
    });

    let chat = responses_to_chat_completions_body(&body).unwrap();
    let anthropic = responses_to_anthropic_messages_body(&body).unwrap();

    assert_eq!(chat["messages"].as_array().unwrap().len(), 1);
    assert_eq!(chat["messages"][0]["content"], "hello");
    assert_eq!(chat["tools"].as_array().unwrap().len(), 2);
    assert_eq!(chat["tools"][1]["function"]["name"], "loaded_later");
    assert_eq!(anthropic["messages"].as_array().unwrap().len(), 1);
    assert_eq!(anthropic["messages"][0]["content"][0]["text"], "hello");
    assert_eq!(anthropic["tools"].as_array().unwrap().len(), 2);
    assert_eq!(anthropic["tools"][1]["name"], "loaded_later");
}

#[test]
fn additional_tools_reject_conflicting_function_definitions() {
    let error = responses_to_anthropic_messages_body(&json!({
        "model":"provider-model",
        "tools":[{
            "type":"function",
            "name":"lookup",
            "parameters":{"type":"object","properties":{"id":{"type":"string"}}}
        }],
        "input":[
            {"role":"user","content":"hello"},
            {
                "type":"additional_tools",
                "role":"developer",
                "tools":[{
                    "type":"function",
                    "name":"lookup",
                    "parameters":{"type":"object","properties":{"id":{"type":"number"}}}
                }]
            }
        ]
    }))
    .unwrap_err();

    assert!(error.to_string().contains("定义冲突的工具 function/lookup"));
}

#[test]
fn loaded_namespace_tools_merge_across_search_outputs() {
    let child = |name: &str, kind: &str| {
        json!({"type":"function", "name":name,
            "parameters":{"type":"object","properties":{"id":{"type":kind}}}})
    };
    let search = |call_id: &str, tools: Value| {
        [
            json!({"type":"tool_search_call","execution":"client","call_id":call_id,
                "status":"completed","arguments":{"goal":"github"}}),
            json!({"type":"tool_search_output","execution":"client","call_id":call_id,
                "status":"completed",
                "tools":[{"type":"namespace","name":"mcp__gh","tools":tools}]}),
        ]
    };
    let body = |last: Value| {
        let mut input = vec![json!({"type":"message","role":"user","content":"hello"})];
        input.extend(search("call-1", json!([child("issue", "string")])));
        input.extend(search("call-2", last));
        json!({"model":"provider-model","tools":[client_tool_search_definition()],"input":input})
    };

    // 第二次搜索返回同一命名空间的其他工具，以及一个已经加载过的工具。
    let request = body(json!([child("pr", "string"), child("issue", "string")]));
    let chat = responses_to_chat_completions_body(&request).unwrap();
    let anthropic = responses_to_anthropic_messages_body(&request).unwrap();
    let expected = [
        TOOL_SEARCH_UPSTREAM_TOOL_NAME.to_string(),
        namespaced_upstream_tool_name(&["mcp__gh".to_string()], "issue"),
        namespaced_upstream_tool_name(&["mcp__gh".to_string()], "pr"),
    ];
    let names = |tools: &Value, pointer: &str| {
        tools
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool.pointer(pointer).unwrap().as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&chat["tools"], "/function/name"), expected);
    assert_eq!(names(&anthropic["tools"], "/name"), expected);

    // 同名工具的定义确实不同时仍然拒绝。
    let conflict = body(json!([child("issue", "number")]));
    for error in [
        responses_to_chat_completions_body(&conflict).unwrap_err(),
        responses_to_anthropic_messages_body(&conflict).unwrap_err(),
    ] {
        assert!(
            error.to_string().contains("mcp__gh.issue 存在定义冲突"),
            "{error}"
        );
    }
}

#[test]
fn additional_tools_require_the_developer_role() {
    let error = responses_to_chat_completions_body(&json!({
        "model":"provider-model",
        "input":[
            {"role":"user","content":"hello"},
            {"type":"additional_tools","role":"user","tools":[]}
        ]
    }))
    .unwrap_err();

    assert!(
        error
            .to_string()
            .contains("additional_tools.role 必须是 developer")
    );
}

#[test]
fn agent_message_items_convert_to_assistant_history() {
    let body = json!({
        "model":"provider-model",
        "input":[
            {"role":"user","content":"inspect the screenshot"},
            {"type":"agent_message","message":"The visual worker saw an error banner."},
            {"type":"agent_message","content":[{"type":"output_text","text":"The selected route is Chat Completions."}]}
        ]
    });

    let chat = responses_to_chat_completions_body(&body).unwrap();
    assert_eq!(
        chat["messages"],
        json!([
            {"role":"user","content":"inspect the screenshot"},
            {"role":"assistant","content":"The visual worker saw an error banner."},
            {"role":"assistant","content":"The selected route is Chat Completions."}
        ])
    );

    let anthropic = responses_to_anthropic_messages_body(&body).unwrap();
    assert_eq!(anthropic["messages"][1]["role"], "assistant");
    assert_eq!(
        anthropic["messages"][1]["content"],
        json!([
            {"type":"text","text":"The visual worker saw an error banner."},
            {"type":"text","text":"The selected route is Chat Completions.",
                "cache_control":{"type":"ephemeral"}}
        ])
    );
}

#[test]
fn collaboration_new_task_and_message_convert_to_user_messages() {
    let mut body = json!({
        "model":"provider-model",
        "input":[
            {"role":"user","content":"continue"},
            {
                "type":"agent_message",
                "author":"/root",
                "recipient":"/root/child",
                "content":[
                    {"type":"input_text","text":"Message Type: NEW_TASK\nTask name: /root/child\nPayload:\n"},
                    {"type":"encrypted_content","encrypted_content":"只读核对任务"}
                ]
            },
            {
                "type":"agent_message",
                "author":"/root",
                "recipient":"/root/child",
                "content":[
                    {"type":"input_text","text":"Message Type: MESSAGE\nTask name: /root/child\nPayload:\n"},
                    {"type":"encrypted_content","encrypted_content":"补充说明"}
                ]
            },
            {
                "type":"agent_message",
                "author":"/root/child",
                "recipient":"/root",
                "content":[
                    {"type":"input_text","text":"Message Type: FINAL_ANSWER\nTask name: /root/child\nPayload:\n"},
                    {"type":"encrypted_content","encrypted_content":"已完成"}
                ]
            },
            {
                "type":"agent_message",
                "author":"/root/child",
                "recipient":"/root",
                "content":[
                    {"type":"input_text","text":"Message Type: MESSAGE\nTask name: /root\nPayload:\n"},
                    {"type":"encrypted_content","encrypted_content":"进度更新"}
                ]
            },
            {
                "type":"agent_message",
                "author":"/root/child",
                "recipient":"/root/child/grandchild",
                "content":[
                    {"type":"input_text","text":"Message Type: MESSAGE\nTask name: /root/child/grandchild\nPayload:\n"},
                    {"type":"encrypted_content","encrypted_content":"下发给孙代理的补充要求"}
                ]
            },
            {
                "type":"agent_message",
                "author":"/root/child/grandchild",
                "recipient":"/root/child",
                "content":[
                    {"type":"input_text","text":"Message Type: MESSAGE\nTask name: /root/child\nPayload:\n"},
                    {"type":"encrypted_content","encrypted_content":"孙代理的进度更新"}
                ]
            }
        ]
    });
    // 非原生线路发送前会把明文协作正文还原为可见文本，这里对齐该顺序。
    assert!(normalize_encrypted_agent_payloads(&mut body));

    let chat = responses_to_chat_completions_body(&body).unwrap();
    let chat_messages = chat["messages"].as_array().unwrap();
    let chat_text = |role: &str| {
        chat_messages
            .iter()
            .filter(|message| message["role"] == role)
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(
        chat_text("user").contains("Message Type: NEW_TASK")
            && chat_text("user").contains("Message Type: MESSAGE")
            && chat_text("user").contains("只读核对任务"),
        "主代理派发的任务与补充说明必须是用户消息：{chat_messages:?}"
    );
    assert!(
        chat_text("assistant").contains("Message Type: FINAL_ANSWER"),
        "子代理返回的最终答复必须保持助手消息：{chat_messages:?}"
    );
    assert!(
        chat_text("assistant").contains("Message Type: MESSAGE")
            && chat_text("assistant").contains("进度更新"),
        "子代理发回根代理的进度消息必须保持助手历史：{chat_messages:?}"
    );
    assert!(
        chat_text("user").contains("下发给孙代理的补充要求"),
        "上级代理发给下级代理的补充要求必须是用户消息：{chat_messages:?}"
    );
    assert!(
        chat_text("assistant").contains("孙代理的进度更新"),
        "下级代理发回上级代理的进度消息必须保持助手历史，不能因为收件人不是根代理就当成用户消息：{chat_messages:?}"
    );

    let anthropic = responses_to_anthropic_messages_body(&body).unwrap();
    let anthropic_messages = anthropic["messages"].as_array().unwrap();
    let anthropic_text = |role: &str| {
        anthropic_messages
            .iter()
            .filter(|message| message["role"] == role)
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(
        anthropic_text("user").contains("Message Type: NEW_TASK")
            && anthropic_text("user").contains("Message Type: MESSAGE")
            && anthropic_text("user").contains("只读核对任务"),
        "Anthropic Messages 线路同样必须把任务正文放在用户消息中：{anthropic_messages:?}"
    );
    assert!(
        anthropic_text("assistant").contains("Message Type: FINAL_ANSWER"),
        "Anthropic Messages 线路的子代理答复必须保持助手角色：{anthropic_messages:?}"
    );
    assert!(
        anthropic_text("assistant").contains("Message Type: MESSAGE")
            && anthropic_text("assistant").contains("进度更新"),
        "Anthropic Messages 线路的子代理进度消息必须保持助手角色：{anthropic_messages:?}"
    );
    assert!(
        anthropic_text("user").contains("下发给孙代理的补充要求"),
        "Anthropic Messages 线路的上级下发补充要求必须是用户消息：{anthropic_messages:?}"
    );
    assert!(
        anthropic_text("assistant").contains("孙代理的进度更新"),
        "Anthropic Messages 线路的下级回报必须保持助手角色：{anthropic_messages:?}"
    );
}

#[test]
fn function_calling_requests_never_end_with_an_assistant_message() {
    let body = json!({
        "model":"provider-model",
        "tools":[{"type":"function","name":"wait_agent","parameters":{"type":"object"}}],
        "input":[
            {"role":"user","content":"keep going"},
            {"type":"function_call","call_id":"call_1","name":"wait_agent","arguments":"{}"},
            {"type":"function_call_output","call_id":"call_1","output":"{\"message\":\"Wait completed.\"}"},
            {
                "type":"agent_message",
                "author":"/root/quota_notice_dismiss",
                "recipient":"/root",
                "content":[{"type":"input_text","text":"Message Type: FINAL_ANSWER\nTask name: /root\nSender: /root/quota_notice_dismiss\nPayload:\nstatus: completed\n"}]
            }
        ]
    });

    let chat = responses_to_chat_completions_body(&body).unwrap();
    let messages = chat["messages"].as_array().unwrap();
    let last = messages.last().unwrap();
    assert_eq!(
        last["role"], "user",
        "结尾的助手消息会被上游当成续写前缀并与函数调用冲突，必须改成用户消息：{messages:?}"
    );
    assert!(last.to_string().contains("Message Type: FINAL_ANSWER"));

    let anthropic = responses_to_anthropic_messages_body(&body).unwrap();
    let anthropic_messages = anthropic["messages"].as_array().unwrap();
    assert_eq!(anthropic_messages.last().unwrap()["role"], "user");
}

#[test]
fn function_calling_requests_drop_a_reasoning_only_trailing_assistant() {
    let body = json!({
        "model":"provider-model",
        "tools":[{"type":"function","name":"run","parameters":{"type":"object"}}],
        "input":[
            {"role":"user","content":"keep going"},
            {"type":"reasoning","content":[{"type":"reasoning_text","text":"计划下一步"}]}
        ]
    });

    let chat = responses_to_chat_completions_body(&body).unwrap();
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.last().unwrap()["role"], "user");
    assert!(
        messages
            .iter()
            .all(|message| message.get("reasoning_content").is_none())
    );
}

#[test]
fn function_calling_requests_keep_a_dangling_tool_call_tail() {
    let body = json!({
        "model":"provider-model",
        "input":[
            {"role":"user","content":"keep going"},
            {"type":"function_call","call_id":"call_1","name":"run","arguments":"{}"}
        ]
    });

    let chat = responses_to_chat_completions_body(&body).unwrap();
    let last = chat["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(last["role"], "assistant");
    assert!(last.get("tool_calls").is_some());
}

#[test]
fn opaque_responses_content_parts_are_ignored_during_chat_fallback_conversion() {
    let body = json!({
        "model":"provider-model",
        "input":[
            {"role":"user","content":"inspect the screenshot"},
            {
                "type":"agent_message",
                "message":"The agent kept visible fallback text.",
                "content":[
                    {"type":"encrypted_content","encrypted_content":"opaque-only-agent-state"}
                ]
            },
            {
                "type":"agent_message",
                "message":"Single object fallback text.",
                "content":{"type":"encrypted_content","encrypted_content":"opaque-single-agent-state"}
            },
            {
                "type":"agent_message",
                "content":[
                    {"type":"encrypted_content","encrypted_content":"opaque-agent-state"},
                    {"type":"output_text","text":"The visual worker saw an error banner."}
                ]
            },
            {
                "type":"message",
                "role":"assistant",
                "content":[
                    {"type":"encrypted_content","encrypted_content":"opaque-assistant-state"},
                    {"type":"refusal","refusal":"I cannot inspect that file."}
                ]
            },
            {
                "role":"user",
                "content":[
                    {"encrypted_content":"opaque-user-state"},
                    {"type":"reasoning","encrypted_content":"opaque-reasoning-part"},
                    {"type":"input_text","text":"try again"}
                ]
            },
            {
                "role":"user",
                "content":{"type":"encrypted_content","encrypted_content":"opaque-single-user-state"}
            }
        ]
    });

    let chat = responses_to_chat_completions_body(&body).unwrap();
    assert_eq!(
        chat["messages"],
        json!([
            {"role":"user","content":"inspect the screenshot"},
            {"role":"assistant","content":"The agent kept visible fallback text."},
            {"role":"assistant","content":"Single object fallback text."},
            {"role":"assistant","content":"The visual worker saw an error banner."},
            {"role":"assistant","content":"I cannot inspect that file."},
            {"role":"user","content":[{"type":"text","text":"try again"}]}
        ])
    );
    assert!(!chat.to_string().contains("opaque"));

    let anthropic = responses_to_anthropic_messages_body(&body).unwrap();
    assert!(!anthropic.to_string().contains("opaque"));
    assert_eq!(anthropic["messages"][1]["content"][0]["type"], "text");
    assert_eq!(
        anthropic["messages"][1]["content"][0]["text"],
        "The agent kept visible fallback text."
    );
    assert_eq!(
        anthropic["messages"][1]["content"][1]["text"],
        "Single object fallback text."
    );
    assert_eq!(
        anthropic["messages"][1]["content"][2]["text"],
        "The visual worker saw an error banner."
    );
    assert_eq!(
        anthropic["messages"][1]["content"][3]["text"],
        "I cannot inspect that file."
    );
}

#[test]
fn nonportable_compaction_history_is_rejected_without_losing_visible_context() {
    let body = json!({
        "model":"provider-model",
        "input":[
            {"role":"user","content":"continue"},
            {"type":"reasoning","id":"rs_1","encrypted_content":"opaque-reasoning"},
            {"type":"compaction","id":"cmp_1","encrypted_content":"opaque-window"},
            {
                "type":"web_search_call",
                "id":"ws_1",
                "status":"completed",
                "action":{"type":"search","query":"provider-side query"}
            }
        ]
    });

    assert!(
        responses_to_chat_completions_body(&body)
            .unwrap_err()
            .to_string()
            .contains("context_not_portable")
    );
    assert!(responses_to_anthropic_messages_body(&body).is_err());
    assert_eq!(body["input"][0]["content"], "continue");

    let missing = responses_to_chat_completions_body(&json!({
        "model":"provider-model",
        "input":[{"type":"compaction","encrypted_content":"opaque-window"}]
    }))
    .unwrap_err();
    assert!(missing.to_string().contains("context_not_portable"));

    let trigger = responses_to_chat_completions_body(&json!({
        "model":"provider-model",
        "input":[
            {"role":"user","content":"full context"},
            {"type":"compaction_trigger"}
        ]
    }))
    .unwrap_err();
    assert!(trigger.to_string().contains("context_not_portable"));

    let active_search = responses_to_chat_completions_body(&json!({
        "model":"provider-model",
        "input":[
            {"role":"user","content":"continue"},
            {"type":"web_search_call","status":"in_progress"}
        ]
    }))
    .unwrap_err();
    assert!(active_search.to_string().contains("web_search_call"));
}

#[test]
fn namespace_tools_expand_to_stable_unique_function_names_and_choices() {
    let body = json!({
        "model":"provider-model",
        "input":"hello",
        "tools":[{
            "type":"namespace",
            "name":"mcp__project_files",
            "tools":[{
                "type":"function",
                "name":"grep",
                "description":"search content",
                "parameters":{"type":"object","properties":{"pattern":{"type":"string"}}}
            }],
            "children":[{
                "type":"namespace",
                "name":"files",
                "tools":[{
                    "type":"function",
                    "name":"lookup_project_entry_with_an_extremely_long_leaf_name",
                    "parameters":{"type":"object","properties":{"path":{"type":"string"}}}
                }]
            }]
        }],
        "tool_choice":{
            "type":"function",
            "namespace":"mcp__project_files.files",
            "name":"lookup_project_entry_with_an_extremely_long_leaf_name"
        }
    });

    let converted = responses_to_chat_completions_request(&body).unwrap();
    let repeated = responses_to_chat_completions_request(&body).unwrap();

    let grep_name = converted.body["tools"][0]["function"]["name"]
        .as_str()
        .unwrap();
    let inspect_name = converted.body["tools"][1]["function"]["name"]
        .as_str()
        .unwrap();
    assert!(grep_name.starts_with(NAMESPACE_UPSTREAM_TOOL_PREFIX));
    assert!(inspect_name.starts_with(NAMESPACE_UPSTREAM_TOOL_PREFIX));
    assert_ne!(grep_name, inspect_name);
    assert_ne!(grep_name, "grep");
    assert!(inspect_name.len() <= UPSTREAM_FUNCTION_NAME_MAX_BYTES);
    assert_eq!(
        repeated.body["tools"][0]["function"]["name"],
        converted.body["tools"][0]["function"]["name"]
    );
    assert_eq!(
        converted.body["tool_choice"]["function"]["name"],
        inspect_name
    );
}

#[test]
fn namespace_children_alias_accepts_function_tools() {
    let converted = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"hello",
        "tools":[{
            "type":"namespace",
            "name":"mcp_files",
            "children":[{
                "type":"function",
                "name":"read",
                "parameters":{"type":"object","properties":{"path":{"type":"string"}}}
            }]
        }]
    }))
    .unwrap();

    let upstream_name = converted.body["tools"][0]["function"]["name"]
        .as_str()
        .unwrap();
    assert!(upstream_name.starts_with(NAMESPACE_UPSTREAM_TOOL_PREFIX));
    assert_eq!(
        converted
            .tool_bridge
            .restore_upstream_name(upstream_name)
            .unwrap(),
        ResponsesToolName {
            kind: ResponsesToolKind::Function,
            namespace: vec!["mcp_files".to_string()],
            name: "read".to_string(),
        }
    );
}

#[test]
fn namespace_additional_tools_rewrite_historical_function_calls() {
    let converted = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":[
            {"role":"user","content":"hello"},
            {
                "type":"additional_tools",
                "role":"developer",
                "tools":[{
                    "type":"namespace",
                    "name":"fs",
                    "tools":[{
                        "type":"function",
                        "name":"read_file",
                        "parameters":{"type":"object","properties":{"path":{"type":"string"}}}
                    }]
                }]
            },
            {"type":"function_call","call_id":"call-1","namespace":"fs","name":"read_file","arguments":{"path":"a.txt"}},
            {"type":"message","role":"assistant","tool_calls":[{
                "id":"call-2",
                "type":"function",
                "namespace":"fs",
                "function":{"name":"read_file","arguments":"{}"}
            }]}
        ]
    }))
    .unwrap();

    let upstream_name = converted.body["tools"][0]["function"]["name"]
        .as_str()
        .unwrap();
    assert_eq!(
        converted.body["messages"][1]["tool_calls"][0]["function"]["name"],
        upstream_name
    );
    assert_eq!(
        converted.body["messages"][2]["tool_calls"][0]["function"]["name"],
        upstream_name
    );
}

#[test]
fn undeclared_namespace_history_calls_rebuild_flat_function_names() {
    let declared = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"hello",
        "tools":[{
            "type":"namespace",
            "name":"mcp__olem",
            "tools":[{
                "type":"function",
                "name":"olem_explore",
                "parameters":{"type":"object","properties":{"query":{"type":"string"}}}
            }]
        }]
    }))
    .unwrap();
    let explore_name = declared.body["tools"][0]["function"]["name"]
        .as_str()
        .unwrap()
        .to_string();

    // 压缩请求和后续轮次不再携带工具声明，历史调用仍按声明时的规则展开。
    let converted = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":[
            {"role":"user","content":"continue"},
            {
                "type":"function_call",
                "call_id":"call-explore",
                "namespace":"mcp__olem",
                "name":"olem_explore",
                "arguments":"{\"query\":\"main\"}"
            },
            {"type":"function_call_output","call_id":"call-explore","output":"src/lib.rs"},
            {
                "type":"function_call",
                "call_id":"call-js",
                "namespace":["mcp__node_repl"],
                "name":"js",
                "arguments":"{\"code\":\"1+1\"}"
            },
            {"type":"function_call_output","call_id":"call-js","output":"2"}
        ]
    }))
    .unwrap();

    assert_eq!(
        converted.body["messages"][1]["tool_calls"][0]["function"]["name"],
        Value::String(explore_name)
    );
    assert_eq!(
        converted.body["messages"][3]["tool_calls"][0]["function"]["name"],
        Value::String(namespaced_upstream_tool_name(
            &["mcp__node_repl".to_string()],
            "js"
        ))
    );
    assert_eq!(converted.body["messages"][2]["role"], "tool");
    assert_eq!(
        converted.body["messages"][2]["tool_call_id"],
        "call-explore"
    );
    assert_eq!(converted.body["messages"][4]["tool_call_id"], "call-js");
    assert!(converted.body.get("tools").is_none());
    assert_eq!(
        converted
            .tool_bridge
            .restore_upstream_name(
                converted.body["messages"][1]["tool_calls"][0]["function"]["name"]
                    .as_str()
                    .unwrap()
            )
            .unwrap()
            .namespace_string()
            .as_deref(),
        Some("mcp__olem")
    );
}

#[test]
fn undeclared_custom_and_tool_search_history_calls_rebuild_flat_names() {
    let custom = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":[
            {"role":"user","content":"apply it"},
            {
                "type":"custom_tool_call",
                "call_id":"call-patch",
                "name":"apply_patch",
                "input":"*** Begin Patch\n*** End Patch"
            },
            {"type":"custom_tool_call_output","call_id":"call-patch","output":"Done!"}
        ]
    }))
    .unwrap();
    assert_eq!(
        custom.body["messages"][1]["tool_calls"][0]["function"]["name"],
        Value::String(custom_upstream_tool_name(&[], "apply_patch"))
    );
    assert_eq!(
        custom
            .tool_bridge
            .restore_upstream_name(&custom_upstream_tool_name(&[], "apply_patch"))
            .unwrap(),
        ResponsesToolName::custom_in_namespace(&[], "apply_patch")
    );

    let tool_search = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":[
            {"role":"user","content":"find a tool"},
            {
                "type":"tool_search_call",
                "execution":"client",
                "call_id":"call-search",
                "arguments":{"goal":"read files"}
            },
            {
                "type":"tool_search_output",
                "execution":"client",
                "call_id":"call-search",
                "tools":[{"type":"function","name":"read_file","parameters":{"type":"object"}}]
            }
        ]
    }))
    .unwrap();
    assert_eq!(
        tool_search.body["messages"][1]["tool_calls"][0]["function"]["name"],
        TOOL_SEARCH_UPSTREAM_TOOL_NAME
    );
    assert_eq!(
        tool_search
            .tool_bridge
            .restore_upstream_name(TOOL_SEARCH_UPSTREAM_TOOL_NAME)
            .unwrap(),
        ResponsesToolName::tool_search()
    );
}

#[test]
fn undeclared_custom_history_restores_streaming_and_final_response_names() {
    let upstream_name = "codey_custom__functions_exec__8fabda7ea015da84";
    let raw_input = "text(1 + 1)";
    let arguments = wrap_custom_tool_input(raw_input).unwrap();
    for tools in [json!([{"type":"custom","name":"apply_patch"}]), json!([])] {
        let converted = responses_to_chat_completions_request(&json!({
            "model":"provider-model",
            "tools":tools,
            "input":[
                {"type":"custom_tool_call","call_id":"call-history",
                 "namespace":"functions","name":"exec","input":"text(1)"},
                {"type":"custom_tool_call_output","call_id":"call-history","output":"1"},
                {"role":"user","content":"continue"}
            ]
        }))
        .unwrap();
        assert_eq!(
            converted.body["messages"][0]["tool_calls"][0]["function"]["name"],
            upstream_name
        );
        assert_eq!(
            converted
                .body
                .get("tools")
                .and_then(Value::as_array)
                .map_or(0, Vec::len),
            tools.as_array().unwrap().len()
        );

        let mut accumulator = ChatSseAccumulator::for_streaming("provider-model");
        let mut stream = ResponsesSseState::new("provider-model", &converted.tool_bridge);
        let split = 18;
        for (name, args) in [
            (&upstream_name[..split], ""),
            (&upstream_name[split..], arguments.as_str()),
        ] {
            accumulator
                .ingest(&json!({"choices":[{"index":0,"delta":{"tool_calls":[{
                    "index":0,"id":"call-next","type":"function",
                    "function":{"name":name,"arguments":args}
                }]}}]}))
                .unwrap();
            stream
                .tool_delta(0, Some("call-next"), Some(name), Some(args), None)
                .unwrap();
        }
        accumulator
            .ingest(&json!({
                "choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]
            }))
            .unwrap();
        let chat = chat_completion_to_responses_body_with_tool_bridge(
            accumulator.into_chat_completion(true).unwrap(),
            "provider-model",
            &converted.tool_bridge,
        )
        .unwrap();
        let streamed = stream_tool_item(stream.tools.get(&0).unwrap()).unwrap();
        let anthropic = anthropic_message_to_responses_body_with_tool_bridge(
            &json!({"type":"message","content":[{
                "type":"tool_use","id":"call-next","name":upstream_name,
                "input":{"input":raw_input}
            }]}),
            "provider-model",
            &converted.tool_bridge,
        )
        .unwrap();
        for item in [&chat["output"][0], &streamed, &anthropic["output"][0]] {
            assert_eq!(item["type"], "custom_tool_call");
            assert_eq!(item["namespace"], "functions");
            assert_eq!(item["name"], "exec");
        }
        assert_eq!(chat["output"][0]["input"], raw_input);
        assert_eq!(anthropic["output"][0]["input"], raw_input);
        assert_eq!(stream.tools.get(&0).unwrap().arguments, arguments);
        let unknown_name = custom_upstream_tool_name(&["functions".to_string()], "missing");
        assert!(
            converted
                .tool_bridge
                .restore_upstream_name(&unknown_name)
                .is_err()
        );
        assert!(
            converted
                .tool_bridge
                .restore_stream_upstream_name(&unknown_name, true)
                .is_err()
        );
    }
}

#[test]
fn undeclared_history_rejects_bridge_name_collisions() {
    let upstream_name = custom_upstream_tool_name(&["functions".to_string()], "exec");
    let custom_call = json!({
        "type":"custom_tool_call","call_id":"call-custom",
        "namespace":"functions","name":"exec","input":"text(1)"
    });
    let plain_call = json!({
        "type":"function_call","call_id":"call-plain","name":upstream_name,"arguments":"{}"
    });
    for (tools, input) in [
        (
            json!([{"type":"function","name":upstream_name,"parameters":{"type":"object"}}]),
            json!([custom_call]),
        ),
        (json!([]), json!([custom_call, plain_call])),
        (json!([]), json!([plain_call, custom_call])),
    ] {
        let error = responses_to_chat_completions_request(&json!({
            "model":"provider-model","tools":tools,"input":input
        }))
        .unwrap_err();
        assert!(error.to_string().contains("冲突"));
    }
}

#[test]
fn custom_tools_wrap_definition_choice_history_and_result() {
    let patch = "*** Begin Patch\n*** Update File: README.md\n@@\n-old\n+new\n*** End Patch";
    let converted = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":[
            {"role":"user","content":"apply it"},
            {"type":"custom_tool_call","call_id":"call-patch","name":"apply_patch","input":patch},
            {"type":"custom_tool_call_output","call_id":"call-patch","output":"Done!"}
        ],
        "tools":[{
            "type":"custom",
            "name":"apply_patch",
            "description":"Apply a patch",
            "format":{"type":"grammar","syntax":"lark","definition":"start: /[\\s\\S]+/"}
        }],
        "tool_choice":{"type":"custom","name":"apply_patch"}
    }))
    .unwrap();

    let upstream_name = converted.body["tools"][0]["function"]["name"]
        .as_str()
        .unwrap();
    assert!(upstream_name.starts_with(CUSTOM_UPSTREAM_TOOL_PREFIX));
    assert!(upstream_name.len() <= UPSTREAM_FUNCTION_NAME_MAX_BYTES);
    assert_eq!(
        converted.body["tools"][0]["function"]["parameters"]["required"],
        json!(["input"])
    );
    assert_eq!(
        converted.body["tools"][0]["function"]["parameters"]["additionalProperties"],
        false
    );
    assert!(
        converted.body["tools"][0]["function"]["description"]
            .as_str()
            .unwrap()
            .contains("\"syntax\":\"lark\"")
    );
    assert_eq!(
        converted.body["tool_choice"]["function"]["name"],
        upstream_name
    );
    assert_eq!(
        converted.body["messages"][1]["tool_calls"][0]["function"]["name"],
        upstream_name
    );
    let wrapped = serde_json::from_str::<Value>(
        converted.body["messages"][1]["tool_calls"][0]["function"]["arguments"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(wrapped["input"], patch);
    assert_eq!(converted.body["messages"][2]["role"], "tool");
    assert_eq!(converted.body["messages"][2]["tool_call_id"], "call-patch");
    assert_eq!(converted.body["messages"][2]["content"], "Done!");

    let anthropic = responses_to_anthropic_messages_body(&json!({
        "model":"provider-model",
        "input":[
            {"role":"user","content":"apply it"},
            {"type":"custom_tool_call","call_id":"call-patch","name":"apply_patch","input":patch},
            {"type":"custom_tool_call_output","call_id":"call-patch","output":"Done!"}
        ],
        "tools":[{"type":"custom","name":"apply_patch"}]
    }))
    .unwrap();
    assert!(
        anthropic["tools"][0]["name"]
            .as_str()
            .unwrap()
            .starts_with(CUSTOM_UPSTREAM_TOOL_PREFIX)
    );
    assert_eq!(
        anthropic["messages"][1]["content"][0]["input"]["input"],
        patch
    );
    assert_eq!(
        anthropic["messages"][2]["content"][0]["type"],
        "tool_result"
    );
    assert_eq!(
        anthropic["messages"][2]["content"][0]["tool_use_id"],
        "call-patch"
    );
}

#[test]
fn custom_response_calls_restore_for_chat_and_anthropic() {
    let converted = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"hello",
        "tools":[{"type":"custom","name":"apply_patch","description":"Apply a patch"}]
    }))
    .unwrap();
    let upstream_name = converted.body["tools"][0]["function"]["name"]
        .as_str()
        .unwrap();
    let raw_input = "*** Begin Patch\n*** End Patch";
    let wrapped = wrap_custom_tool_input(raw_input).unwrap();

    let chat = chat_completion_to_responses_body_with_tool_bridge(
        json!({
            "choices":[{"message":{"role":"assistant","tool_calls":[{
                "id":"call-chat",
                "type":"function",
                "function":{"name":upstream_name,"arguments":wrapped}
            }]},"finish_reason":"tool_calls"}]
        }),
        "provider-model",
        &converted.tool_bridge,
    )
    .unwrap();
    assert_eq!(chat["output"][0]["type"], "custom_tool_call");
    assert_eq!(chat["output"][0]["name"], "apply_patch");
    assert_eq!(chat["output"][0]["input"], raw_input);
    assert!(
        chat["output"][0]["id"]
            .as_str()
            .unwrap()
            .starts_with("ctc_codey_")
    );

    let anthropic = anthropic_message_to_responses_body_with_tool_bridge(
        &json!({
            "type":"message",
            "content":[{
                "type":"tool_use",
                "id":"call-anthropic",
                "name":upstream_name,
                "input":{"input":raw_input}
            }]
        }),
        "provider-model",
        &converted.tool_bridge,
    )
    .unwrap();
    assert_eq!(anthropic["output"][0]["type"], "custom_tool_call");
    assert_eq!(anthropic["output"][0]["name"], "apply_patch");
    assert_eq!(anthropic["output"][0]["input"], raw_input);
}

#[test]
fn namespace_custom_tools_bridge_for_anthropic_requests_and_responses() {
    let raw_input = "*** Begin Patch\n*** End Patch";
    let converted = responses_to_anthropic_messages_request(&json!({
        "model":"provider-model",
        "input":[
            "apply it",
            {
                "type":"custom_tool_call",
                "call_id":"call-patch",
                "namespace":"workspace",
                "name":"apply_patch",
                "input":raw_input
            }
        ],
        "tools":[{
            "type":"namespace",
            "name":"workspace",
            "tools":[{
                "type":"custom",
                "name":"apply_patch",
                "description":"Apply a patch"
            }]
        }],
        "tool_choice":{
            "type":"custom",
            "namespace":"workspace",
            "name":"apply_patch"
        }
    }))
    .unwrap();

    let upstream_name = converted.body["tools"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(upstream_name.starts_with(CUSTOM_UPSTREAM_TOOL_PREFIX));
    assert_eq!(
        converted.body["tool_choice"]["name"],
        Value::String(upstream_name.clone())
    );
    assert_eq!(
        converted.body["messages"][1]["content"][0]["name"],
        Value::String(upstream_name.clone())
    );
    assert_eq!(
        converted.body["messages"][1]["content"][0]["input"]["input"],
        raw_input
    );

    let restored = anthropic_message_to_responses_body_with_tool_bridge(
        &json!({
            "type":"message",
            "content":[{
                "type":"tool_use",
                "id":"call-result",
                "name":upstream_name,
                "input":{"input":raw_input}
            }]
        }),
        "provider-model",
        &converted.tool_bridge,
    )
    .unwrap();
    assert_eq!(restored["output"][0]["type"], "custom_tool_call");
    assert_eq!(restored["output"][0]["namespace"], "workspace");
    assert_eq!(restored["output"][0]["name"], "apply_patch");
    assert_eq!(restored["output"][0]["input"], raw_input);
}

#[test]
fn custom_tools_deduplicate_identical_definitions_and_reject_conflicts() {
    let definition = json!({
        "type":"custom",
        "name":"apply_patch",
        "format":{"type":"grammar","syntax":"lark","definition":"start: /.+/"}
    });
    let converted = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"hello",
        "tools":[definition.clone(), definition]
    }))
    .unwrap();
    assert_eq!(converted.body["tools"].as_array().unwrap().len(), 1);

    let conflict = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"hello",
        "tools":[
            {"type":"custom","name":"apply_patch","description":"first"},
            {"type":"custom","name":"apply_patch","description":"second"}
        ]
    }))
    .unwrap_err();
    assert!(conflict.to_string().contains("定义冲突"));

    let generated = custom_upstream_tool_name(&[], "apply_patch");
    let collision = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"hello",
        "tools":[
            {"type":"function","name":generated,"parameters":{"type":"object"}},
            {"type":"custom","name":"apply_patch"}
        ]
    }))
    .unwrap_err();
    assert!(collision.to_string().contains("冲突"));
}

#[test]
fn custom_streaming_waits_for_the_complete_json_wrapper() {
    let converted = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"hello",
        "tools":[{"type":"custom","name":"apply_patch"}]
    }))
    .unwrap();
    let upstream_name = converted.body["tools"][0]["function"]["name"]
        .as_str()
        .unwrap();
    let mut stream = ResponsesSseState::new("provider-model", &converted.tool_bridge);

    let events = stream
        .tool_delta(
            0,
            Some("call-patch"),
            Some(upstream_name),
            Some("{\"input\":\"*** Begin"),
            None,
        )
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["type"], "response.output_item.added");
    assert_eq!(events[0]["item"]["type"], "custom_tool_call");
    assert_eq!(events[0]["item"]["name"], "apply_patch");
    assert_eq!(events[0]["item"]["input"], "");

    let events = stream
        .tool_delta(0, None, None, Some(" Patch\"}"), None)
        .unwrap();
    assert!(events.is_empty());
    assert_eq!(
        custom_tool_input_from_arguments(
            &stream.tools.get(&0).unwrap().arguments,
            "test custom arguments"
        )
        .unwrap(),
        "*** Begin Patch"
    );
}

#[test]
fn client_tool_search_bridges_to_stable_chat_and_anthropic_functions() {
    let body = json!({
        "model":"provider-model",
        "input":"find a filesystem tool",
        "tools":[client_tool_search_definition()],
        "tool_choice":{"type":"tool_search"}
    });

    let chat = responses_to_chat_completions_request(&body).unwrap();
    let repeated = responses_to_chat_completions_request(&body).unwrap();
    assert_eq!(
        chat.body["tools"][0]["function"]["name"],
        TOOL_SEARCH_UPSTREAM_TOOL_NAME
    );
    assert_eq!(
        repeated.body["tools"][0]["function"]["name"],
        chat.body["tools"][0]["function"]["name"]
    );
    assert_eq!(
        chat.body["tools"][0]["function"]["description"],
        "Search the client tool catalog"
    );
    assert_eq!(
        chat.body["tools"][0]["function"]["parameters"],
        client_tool_search_definition()["parameters"]
    );
    assert_eq!(
        chat.body["tool_choice"]["function"]["name"],
        TOOL_SEARCH_UPSTREAM_TOOL_NAME
    );
    assert_eq!(
        chat.tool_bridge
            .restore_upstream_name(TOOL_SEARCH_UPSTREAM_TOOL_NAME)
            .unwrap(),
        ResponsesToolName::tool_search()
    );

    let anthropic = responses_to_anthropic_messages_request(&body).unwrap();
    assert_eq!(
        anthropic.body["tools"][0]["name"],
        TOOL_SEARCH_UPSTREAM_TOOL_NAME
    );
    assert_eq!(
        anthropic.body["tools"][0]["description"],
        "Search the client tool catalog"
    );
    assert_eq!(
        anthropic.body["tools"][0]["input_schema"],
        client_tool_search_definition()["parameters"]
    );
    assert_eq!(
        anthropic.body["tool_choice"]["name"],
        TOOL_SEARCH_UPSTREAM_TOOL_NAME
    );
}

#[test]
fn client_tool_search_requires_description_and_object_parameters() {
    for tool in [
        json!({
            "type":"tool_search",
            "execution":"client",
            "parameters":{"type":"object"}
        }),
        json!({
            "type":"tool_search",
            "execution":"client",
            "description":"Search the client tool catalog"
        }),
        json!({
            "type":"tool_search",
            "execution":"client",
            "description":"Search the client tool catalog",
            "parameters":[]
        }),
    ] {
        let error = responses_to_chat_completions_request(&json!({
            "model":"provider-model",
            "input":"find a tool",
            "tools":[tool]
        }))
        .unwrap_err();
        assert!(
            error.to_string().contains("tool_search.description")
                || error.to_string().contains("tool_search.parameters")
        );
    }

    let conflict = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"find a tool",
        "tools":[
            client_tool_search_definition(),
            {
                "type":"tool_search",
                "execution":"client",
                "description":"A conflicting search definition",
                "parameters":{"type":"object","properties":{}}
            }
        ]
    }))
    .unwrap_err();
    assert!(conflict.to_string().contains("tool_search 存在定义冲突"));
}

#[test]
fn client_tool_search_history_requires_client_execution_and_object_arguments() {
    for output in [
        json!({
            "type":"tool_search_output",
            "call_id":"call-search-history",
            "tools":[]
        }),
        json!({
            "type":"tool_search_output",
            "execution":"server",
            "call_id":"call-search-history",
            "tools":[]
        }),
    ] {
        let error = responses_to_chat_completions_request(&json!({
            "model":"provider-model",
            "tools":[client_tool_search_definition()],
            "input":[output]
        }))
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("tool_search_output 缺少 execution=client")
                || error
                    .to_string()
                    .contains("tool_search_output.execution=server 不受支持")
        );
    }

    for arguments in [json!([]), json!("not an object")] {
        let error = responses_to_chat_completions_request(&json!({
            "model":"provider-model",
            "tools":[client_tool_search_definition()],
            "input":[{
                "type":"tool_search_call",
                "execution":"client",
                "call_id":"call-search-history",
                "arguments":arguments
            }]
        }))
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("tool_search_call.arguments 必须是 JSON 对象")
        );
    }
}

#[test]
fn client_tool_search_calls_restore_for_chat_and_anthropic() {
    let converted = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"find a tool",
        "tools":[client_tool_search_definition()]
    }))
    .unwrap();
    let arguments = "{\"goal\":\"filesystem access\"}";

    let chat = chat_completion_to_responses_body_with_tool_bridge(
        json!({
            "choices":[{"message":{"role":"assistant","tool_calls":[{
                "id":"call-search-chat",
                "type":"function",
                "function":{"name":TOOL_SEARCH_UPSTREAM_TOOL_NAME,"arguments":arguments}
            }]},"finish_reason":"tool_calls"}]
        }),
        "provider-model",
        &converted.tool_bridge,
    )
    .unwrap();
    assert_eq!(chat["output"][0]["type"], "tool_search_call");
    assert_eq!(chat["output"][0]["execution"], "client");
    assert_eq!(chat["output"][0]["call_id"], "call-search-chat");
    assert_eq!(chat["output"][0]["status"], "completed");
    assert_eq!(
        chat["output"][0]["arguments"],
        json!({"goal":"filesystem access"})
    );
    assert!(chat["output"][0].get("name").is_none());

    let anthropic = anthropic_message_to_responses_body_with_tool_bridge(
        &json!({
            "type":"message",
            "content":[{
                "type":"tool_use",
                "id":"call-search-anthropic",
                "name":TOOL_SEARCH_UPSTREAM_TOOL_NAME,
                "input":{"goal":"calendar tools"}
            }]
        }),
        "provider-model",
        &converted.tool_bridge,
    )
    .unwrap();
    assert_eq!(anthropic["output"][0]["type"], "tool_search_call");
    assert_eq!(anthropic["output"][0]["execution"], "client");
    assert_eq!(anthropic["output"][0]["call_id"], "call-search-anthropic");
    assert_eq!(
        anthropic["output"][0]["arguments"],
        json!({"goal":"calendar tools"})
    );
}

#[test]
fn client_tool_search_history_round_trips_and_promotes_loaded_tools() {
    let converted = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "tools":[client_tool_search_definition()],
        "input":[
            {"type":"message","role":"user","content":"find a tool"},
            {
                "type":"tool_search_call",
                "execution":"client",
                "call_id":"call-search-history",
                "status":"completed",
                "arguments":{"goal":"read files"}
            },
            {
                "type":"tool_search_output",
                "execution":"client",
                "call_id":"call-search-history",
                "status":"completed",
                "tools":[{
                    "type":"function",
                    "name":"read_file",
                    "description":"Read a file",
                    "defer_loading":true,
                    "parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}
                },{
                    "type":"namespace",
                    "name":"filesystem",
                    "tools":[{
                        "type":"function",
                        "name":"list_files",
                        "description":"List files",
                        "defer_loading":true,
                        "parameters":{"type":"object","properties":{}}
                    }]
                }]
            }
        ]
    }))
    .unwrap();

    assert_eq!(converted.body["tools"].as_array().unwrap().len(), 3);
    assert_eq!(
        converted.body["tools"][0]["function"]["name"],
        TOOL_SEARCH_UPSTREAM_TOOL_NAME
    );
    assert_eq!(converted.body["tools"][1]["function"]["name"], "read_file");
    assert!(
        converted.body["tools"][1]["function"]
            .get("defer_loading")
            .is_none()
    );
    assert_eq!(
        converted.body["tools"][2]["function"]["name"],
        namespaced_upstream_tool_name(&["filesystem".to_string()], "list_files")
    );
    assert!(
        converted.body["tools"][2]["function"]
            .get("defer_loading")
            .is_none()
    );
    assert_eq!(
        converted.body["messages"][1]["tool_calls"][0]["function"]["name"],
        TOOL_SEARCH_UPSTREAM_TOOL_NAME
    );
    assert_eq!(
        converted.body["messages"][1]["tool_calls"][0]["id"],
        "call-search-history"
    );
    assert_eq!(
        converted.body["messages"][1]["tool_calls"][0]["function"]["arguments"],
        "{\"goal\":\"read files\"}"
    );
    assert_eq!(converted.body["messages"][2]["role"], "tool");
    assert_eq!(
        converted.body["messages"][2]["tool_call_id"],
        "call-search-history"
    );
    let result =
        serde_json::from_str::<Value>(converted.body["messages"][2]["content"].as_str().unwrap())
            .unwrap();
    assert_eq!(result["tools"][0]["name"], "read_file");

    let anthropic = responses_to_anthropic_messages_request(&json!({
        "model":"provider-model",
        "tools":[client_tool_search_definition()],
        "input":[
            {"role":"user","content":"find a tool"},
            {"type":"tool_search_call","execution":"client","call_id":"call-search-history","arguments":{"goal":"read files"}},
            {"type":"tool_search_output","execution":"client","call_id":"call-search-history","tools":[{"type":"function","name":"read_file","defer_loading":true,"parameters":{"type":"object"}}]}
        ]
    }))
    .unwrap();
    assert_eq!(anthropic.body["tools"].as_array().unwrap().len(), 2);
    assert_eq!(
        anthropic.body["messages"][1]["content"][0]["type"],
        "tool_use"
    );
    assert_eq!(
        anthropic.body["messages"][1]["content"][0]["input"],
        json!({"goal":"read files"})
    );
    assert_eq!(
        anthropic.body["messages"][2]["content"][0]["type"],
        "tool_result"
    );
}

#[test]
fn client_tool_search_streaming_restores_native_items_without_function_events() {
    let converted = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"find a tool",
        "tools":[client_tool_search_definition()]
    }))
    .unwrap();
    let mut stream = ResponsesSseState::new("provider-model", &converted.tool_bridge);

    let first = stream
        .tool_delta(
            0,
            Some("call-search-stream"),
            Some(TOOL_SEARCH_UPSTREAM_TOOL_NAME),
            Some("{\"goal\":"),
            None,
        )
        .unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0]["type"], "response.output_item.added");
    assert_eq!(first[0]["item"]["type"], "tool_search_call");
    assert_eq!(first[0]["item"]["execution"], "client");
    assert_eq!(first[0]["item"]["arguments"], json!({}));
    assert!(
        !serde_json::to_string(&first)
            .unwrap()
            .contains("function_call_arguments")
    );

    let second = stream
        .tool_delta(0, None, None, Some("\"filesystem\"}"), None)
        .unwrap();
    assert!(second.is_empty());
    let done = stream_tool_item(stream.tools.get(&0).unwrap()).unwrap();
    assert_eq!(done["type"], "tool_search_call");
    assert_eq!(done["execution"], "client");
    assert_eq!(done["call_id"], "call-search-stream");
    assert_eq!(done["arguments"], json!({"goal":"filesystem"}));
}

#[test]
fn responses_web_search_drops_ambient_auto_but_rejects_omitted_selection() {
    let omitted = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"normal conversation",
        "tools":[{"type":"web_search"}]
    }))
    .unwrap_err();
    assert!(omitted.to_string().contains("可选 web_search"));

    let auto = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"normal conversation",
        "tools":[
            {"type":"web_search"},
            {"type":"function","name":"lookup","parameters":{"type":"object","properties":{}}}
        ],
        "tool_choice":"auto"
    }))
    .unwrap();
    assert!(auto.body.get("web_search_options").is_none());
    assert_eq!(auto.body["tool_choice"], "auto");
    assert_eq!(auto.body["tools"].as_array().unwrap().len(), 1);
    assert_eq!(auto.body["tools"][0]["function"]["name"], "lookup");

    let additional = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":[
            {"role":"user","content":"search the web"},
            {"type":"additional_tools","role":"developer","tools":[{"type":"web_search"}]}
        ]
    }))
    .unwrap_err();
    assert!(additional.to_string().contains("可选 web_search"));

    let chat = responses_to_chat_completions_request(&json!({
        "model":"gpt-5-search-api",
        "input":"search the web",
        "tools":[{
            "type":"web_search_preview",
            "search_context_size":"low",
            "user_location":{
                "type":"approximate",
                "country":"US",
                "city":"San Francisco",
                "region":"California",
                "timezone":"America/Los_Angeles"
            }
        }],
        "tool_choice":{"type":"web_search_preview"}
    }))
    .unwrap();

    assert!(chat.body.get("tools").is_none());
    assert!(chat.body.get("tool_choice").is_none());
    assert_eq!(
        chat.body["web_search_options"],
        json!({
            "search_context_size":"low",
            "user_location":{
                "type":"approximate",
                "approximate":{
                    "country":"US",
                    "city":"San Francisco",
                    "region":"California",
                    "timezone":"America/Los_Angeles"
                }
            }
        })
    );
}

#[test]
fn responses_web_search_required_only_maps_and_required_mixed_fails_closed() {
    let required = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"search the web",
        "tools":[{"type":"web_search","search_context_size":"medium"}],
        "tool_choice":"required"
    }))
    .unwrap();
    assert_eq!(
        required.body["web_search_options"],
        json!({"search_context_size":"medium"})
    );
    assert!(required.body.get("tools").is_none());
    assert!(required.body.get("tool_choice").is_none());

    let error = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"use a required tool",
        "tools":[
            {"type":"web_search"},
            {"type":"function","name":"lookup","parameters":{"type":"object","properties":{}}}
        ],
        "tool_choice":"required"
    }))
    .unwrap_err();
    assert!(error.to_string().contains("tool_choice=required"));
    assert!(error.to_string().contains("无法无损表达"));

    let explicit_mixed = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"search the web",
        "tools":[
            {"type":"web_search"},
            {"type":"function","name":"lookup","parameters":{"type":"object","properties":{}}}
        ],
        "tool_choice":{"type":"web_search"}
    }))
    .unwrap_err();
    assert!(explicit_mixed.to_string().contains("仍包含其他工具"));

    let sources = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"search the web",
        "tools":[{"type":"web_search"}],
        "tool_choice":{"type":"web_search"},
        "include":["web_search_call.action.sources"]
    }))
    .unwrap_err();
    assert!(sources.to_string().contains("action.sources"));
}

#[test]
fn responses_explicit_web_search_requires_a_declared_search_tool() {
    let error = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"search the web",
        "tool_choice":{"type":"web_search"}
    }))
    .unwrap_err();
    assert!(error.to_string().contains("未在 tools 中声明的 web_search"));
}

#[test]
fn responses_web_search_respects_none_and_function_tool_choice() {
    let tools = json!([
        {"type":"web_search"},
        {"type":"function","name":"lookup","parameters":{"type":"object","properties":{}}}
    ]);
    let none = responses_to_chat_completions_request(&json!({
        "model":"gpt-5-search-api",
        "input":"search disabled",
        "tools":tools,
        "tool_choice":"none"
    }))
    .unwrap();
    assert!(none.body.get("web_search_options").is_none());
    assert_eq!(none.body["tool_choice"], "none");
    assert_eq!(none.body["tools"].as_array().unwrap().len(), 1);

    let function = responses_to_chat_completions_request(&json!({
        "model":"gpt-5-search-api",
        "input":"call lookup",
        "tools":tools,
        "tool_choice":{"type":"function","name":"lookup"}
    }))
    .unwrap();
    assert!(function.body.get("web_search_options").is_none());
    assert_eq!(function.body["tool_choice"]["function"]["name"], "lookup");
}

#[test]
fn responses_web_search_rejects_unsupported_chat_options_and_anthropic() {
    for tool in [
        json!({"type":"web_search","filters":{"allowed_domains":["example.com"]}}),
        json!({"type":"web_search","return_token_budget":2048}),
        json!({"type":"web_search","external_web_access":false}),
        json!({"type":"web_search","search_context_size":"tiny"}),
    ] {
        let error = responses_to_chat_completions_request(&json!({
            "model":"gpt-5-search-api",
            "input":"search",
            "tools":[tool]
        }))
        .unwrap_err();
        assert!(
            error.to_string().contains("web_search")
                || error.to_string().contains("external_web_access")
        );
    }

    let error = responses_to_anthropic_messages_request(&json!({
        "model":"claude-test",
        "input":"search",
        "tools":[{"type":"web_search"}],
        "tool_choice":{"type":"web_search"}
    }))
    .unwrap_err();
    assert!(
        error.to_string().contains("web_search_options")
            || error.to_string().contains("支持 Responses 的线路")
    );

    let error = responses_to_anthropic_messages_request(&json!({
        "model":"claude-test",
        "input":"search",
        "tools":[{"type":"web_search"}]
    }))
    .unwrap_err();
    assert!(error.to_string().contains("可选 web_search"));

    let ambient = responses_to_anthropic_messages_request(&json!({
        "model":"claude-test",
        "input":"normal conversation",
        "tools":[{"type":"web_search"}],
        "tool_choice":"auto"
    }))
    .unwrap();
    assert!(ambient.body.get("tools").is_none());
    assert!(ambient.body.get("tool_choice").is_none());
}

#[test]
fn chat_search_annotations_are_preserved_in_responses_output_text() {
    let body = chat_completion_to_responses_body(
        json!({
            "id":"chatcmpl-search",
            "created":123,
            "choices":[{
                "message":{
                    "role":"assistant",
                    "content":"OpenAI released a search model.",
                    "annotations":[{
                        "type":"url_citation",
                        "url_citation":{
                            "url":"https://openai.com/",
                            "title":"OpenAI",
                            "start_index":0,
                            "end_index":6
                        }
                    }]
                },
                "finish_reason":"stop"
            }]
        }),
        "gpt-5-search-api",
    )
    .unwrap();

    assert_eq!(
        body["output"][0]["content"][0]["annotations"][0],
        json!({
            "type": "url_citation",
            "url": "https://openai.com/",
            "title": "OpenAI",
            "start_index": 0,
            "end_index": 6
        })
    );
}

#[test]
fn namespace_tools_fail_closed_on_conflicts_and_unsupported_tool_kinds() {
    let duplicate = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"hello",
        "tools":[{
            "type":"namespace",
            "name":"fs",
            "tools":[
                {"type":"function","name":"read","parameters":{"type":"object","properties":{"path":{"type":"string"}}}},
                {"type":"function","name":"read","parameters":{"type":"object","properties":{"path":{"type":"number"}}}}
            ]
        }]
    }))
    .unwrap_err();
    assert!(duplicate.to_string().contains("存在定义冲突"));

    for tool in [
        json!({"type":"tool_search"}),
        json!({"type":"tool_search","execution":"server"}),
    ] {
        let error = responses_to_chat_completions_request(&json!({
            "model":"provider-model",
            "input":"hello",
            "tools":[tool]
        }))
        .unwrap_err();
        assert!(
            error.to_string().contains("支持 Responses 的线路")
                || error.to_string().contains("仅 execution=client 可桥接")
        );
    }
}

#[test]
fn namespace_expansion_rejects_collisions_with_plain_function_names() {
    let generated = namespaced_upstream_tool_name(&["fs".to_string()], "read");

    let error = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"hello",
        "tools":[
            {"type":"function","name":generated,"parameters":{"type":"object","properties":{}}},
            {"type":"namespace","name":"fs","tools":[
                {"type":"function","name":"read","parameters":{"type":"object","properties":{}}}
            ]}
        ]
    }))
    .unwrap_err();

    assert!(error.to_string().contains("冲突"));
}

#[test]
fn namespace_response_names_restore_for_chat_and_anthropic_outputs() {
    let converted = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"hello",
        "tools":[{"type":"namespace","name":"fs","tools":[
            {"type":"function","name":"read","parameters":{"type":"object","properties":{}}}
        ]}]
    }))
    .unwrap();
    let upstream_name = converted.body["tools"][0]["function"]["name"]
        .as_str()
        .unwrap();

    let chat = chat_completion_to_responses_body_with_tool_bridge(
        json!({
            "choices":[{"message":{"role":"assistant","tool_calls":[{
                "id":"call-chat",
                "type":"function",
                "function":{"name":upstream_name,"arguments":"{\"path\":\"a.txt\"}"}
            }]},"finish_reason":"tool_calls"}]
        }),
        "provider-model",
        &converted.tool_bridge,
    )
    .unwrap();
    assert_eq!(chat["output"][0]["name"], "read");
    assert_eq!(chat["output"][0]["namespace"], "fs");

    let anthropic = anthropic_message_to_responses_body_with_tool_bridge(
        &json!({
            "type":"message",
            "content":[{"type":"tool_use","id":"call-anthropic","name":upstream_name,"input":{"path":"a.txt"}}]
        }),
        "provider-model",
        &converted.tool_bridge,
    )
    .unwrap();
    assert_eq!(anthropic["output"][0]["name"], "read");
    assert_eq!(anthropic["output"][0]["namespace"], "fs");
}

fn dsml_namespace_tool_bridge() -> (ResponsesToolBridge, String) {
    let converted = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"hello",
        "tools":[{"type":"namespace","name":"agents","tools":[
            {"type":"function","name":"wait_agent","parameters":{"type":"object"}}
        ]}]
    }))
    .unwrap();
    let upstream_name = converted.body["tools"][0]["function"]["name"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        upstream_name,
        "codey_ns__agents_wait_agent__05c0bf41c2c6afa4"
    );
    (converted.tool_bridge, upstream_name)
}

#[test]
fn namespace_dsml_restores_logged_name_without_changing_arguments() {
    let (bridge, upstream_name) = dsml_namespace_tool_bridge();
    let malformed =
        format!("{upstream_name}</｜｜DSML｜｜ parameter> <｜｜DSML｜｜ parameter name=");
    for arguments in ["{\"timeout_ms\":30000}", "", "{invalid-json"] {
        let response = chat_completion_to_responses_body_with_tool_bridge(
            json!({"choices":[{"message":{"role":"assistant","tool_calls":[{
                "id":"call-dsml","type":"function",
                "function":{"name":malformed,"arguments":arguments}
            }]},"finish_reason":"tool_calls"}]}),
            "provider-model",
            &bridge,
        )
        .unwrap();
        assert_eq!(response["output"][0]["name"], "wait_agent");
        assert_eq!(response["output"][0]["namespace"], "agents");
        assert_eq!(response["output"][0]["arguments"], arguments);
    }
}

#[test]
fn namespace_dsml_streaming_handles_every_name_character_split() {
    let (bridge, upstream_name) = dsml_namespace_tool_bridge();
    let malformed =
        format!("{upstream_name}</｜｜DSML｜｜ parameter> <｜｜DSML｜｜ parameter name=");
    for split in malformed.char_indices().map(|(index, _)| index) {
        let mut accumulator = ChatSseAccumulator::for_streaming("provider-model");
        let mut stream = ResponsesSseState::new("provider-model", &bridge);
        let mut events = Vec::new();
        for (name, arguments) in [
            (&malformed[..split], "{\"timeout_ms\":"),
            (&malformed[split..], "30000}"),
        ] {
            accumulator
                .ingest(&json!({"choices":[{"index":0,"delta":{"tool_calls":[{
                    "index":0,"id":"call-dsml","type":"function",
                    "function":{"name":name,"arguments":arguments}
                }]}}]}))
                .unwrap();
            events.extend(
                stream
                    .tool_delta(0, Some("call-dsml"), Some(name), Some(arguments), None)
                    .unwrap(),
            );
        }
        accumulator
            .ingest(&json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}))
            .unwrap();
        let completed = chat_completion_to_responses_body_with_tool_bridge(
            accumulator.into_chat_completion(true).unwrap(),
            "provider-model",
            &bridge,
        )
        .unwrap();
        let added = events
            .iter()
            .filter(|event| event["type"] == "response.output_item.added")
            .collect::<Vec<_>>();
        assert_eq!(added.len(), 1, "split={split}");
        assert_eq!(added[0]["item"]["name"], "wait_agent");
        assert_eq!(added[0]["item"]["namespace"], "agents");
        let streamed = stream_tool_item(stream.tools.get(&0).unwrap()).unwrap();
        assert_eq!(streamed["name"], completed["output"][0]["name"]);
        assert_eq!(streamed["namespace"], completed["output"][0]["namespace"]);
        assert_eq!(streamed["arguments"], "{\"timeout_ms\":30000}");
    }
}

#[test]
fn upstream_tool_name_errors_do_not_echo_names_or_dsml_payloads() {
    let (mut bridge, namespace_name) = dsml_namespace_tool_bridge();
    bridge
        .upstream_name_for_call(&ResponsesToolName::custom_in_namespace(&[], "patch"))
        .unwrap();
    for (name, category) in [
        (format!("{namespace_name}</private-input>"), "DSML"),
        (
            format!("{NAMESPACE_UPSTREAM_TOOL_PREFIX}private-input"),
            "namespace",
        ),
        (
            format!("{CUSTOM_UPSTREAM_TOOL_PREFIX}private-input"),
            "custom",
        ),
    ] {
        for error in [
            bridge.restore_upstream_name(&name).unwrap_err(),
            bridge
                .restore_stream_upstream_name(&name, true)
                .unwrap_err(),
        ] {
            let detail = format!("{error:#}");
            assert!(detail.contains(category));
            assert!(!detail.contains("private-input"));
        }
    }
}

#[test]
fn namespace_dsml_rejects_unknown_names_and_incomplete_or_unknown_boundaries() {
    let (bridge, upstream_name) = dsml_namespace_tool_bridge();
    let unknown = namespaced_upstream_tool_name(&["other_agents".to_string()], "wait_agent");
    for name in [
        format!("{unknown}</｜｜DSML｜｜ parameter>"),
        format!("{upstream_name}wrong</｜｜DSML｜｜ parameter>"),
        format!(
            "{}</｜｜DSML｜｜ parameter>",
            upstream_name.replace("05c0bf41c2c6afa4", "05c0bf41c2c6afa5")
        ),
        format!("{upstream_name}<"),
        format!("{upstream_name}</｜｜DSML｜｜ parameter"),
        format!("{upstream_name}</｜｜DSML｜｜ invoke>"),
        format!("{upstream_name}</｜｜DSML｜｜ parameterized>"),
        format!("{upstream_name} </｜｜DSML｜｜ parameter>"),
    ] {
        assert!(bridge.restore_upstream_name(&name).is_err(), "{name}");
        assert!(
            bridge.restore_stream_upstream_name(&name, true).is_err(),
            "{name}"
        );
    }
}

#[test]
fn namespace_dsml_boundary_disambiguates_declared_name_prefixes() {
    let (mut bridge, upstream_name) = dsml_namespace_tool_bridge();
    let longer_name = format!("{upstream_name}_longer");
    let mut longer_tool = bridge.restore_upstream_name(&upstream_name).unwrap();
    longer_tool.name = "wait_agent_longer".to_string();
    bridge
        .upstream_to_response
        .insert(longer_name.clone(), longer_tool.clone());
    assert!(
        bridge
            .restore_stream_upstream_name(&upstream_name, false)
            .unwrap()
            .is_none()
    );
    assert!(
        bridge
            .restore_stream_upstream_name(&format!("{upstream_name}</｜｜DSML"), false)
            .unwrap()
            .is_none()
    );
    for (name, expected) in [
        (
            upstream_name.clone(),
            bridge.restore_upstream_name(&upstream_name).unwrap(),
        ),
        (longer_name, longer_tool),
    ] {
        assert_eq!(
            bridge
                .restore_stream_upstream_name(&format!("{name}</｜｜DSML｜｜ parameter>"), false)
                .unwrap(),
            Some(expected)
        );
    }
}

#[test]
fn namespace_dsml_does_not_repair_other_tool_kinds() {
    let (mut bridge, _) = dsml_namespace_tool_bridge();
    for tool in [
        ResponsesToolName::plain("lookup"),
        ResponsesToolName::custom_in_namespace(&["functions".to_string()], "apply_patch"),
        ResponsesToolName::tool_search(),
    ] {
        let name = bridge.upstream_name_for_call(&tool).unwrap();
        assert_eq!(bridge.restore_upstream_name(&name).unwrap(), tool);
        let malformed = format!("{name}</｜｜DSML｜｜ parameter>");
        for result in [
            bridge.restore_upstream_name(&malformed),
            bridge
                .restore_stream_upstream_name(&malformed, true)
                .map(Option::unwrap),
        ] {
            if tool.is_custom() {
                assert!(result.is_err());
            } else {
                assert_eq!(result.unwrap(), ResponsesToolName::plain(&malformed));
            }
        }
    }
}

#[tokio::test]
async fn namespace_dsml_stream_finish_revalidates_previously_emitted_names() {
    let (bridge, upstream_name) = dsml_namespace_tool_bridge();
    for (suffix, valid) in [
        (
            "</｜｜DSML｜｜ parameter> <｜｜DSML｜｜ parameter name=",
            true,
        ),
        ("</｜｜DSML｜｜ parameter", false),
        ("</｜｜DSML｜｜ invoke>", false),
        ("wrong</｜｜DSML｜｜ parameter>", false),
    ] {
        let (socket, mut peer) = local_websocket_pair().await;
        let mut downstream = WebSocketResponsesDownstream::new(socket);
        let mut stream = ResponsesSseState::new("provider-model", &bridge);
        stream.start(&mut downstream).await.unwrap();
        let events = stream
            .tool_delta(0, Some("call-dsml"), Some(&upstream_name), Some("{}"), None)
            .unwrap();
        assert_eq!(events[0]["item"]["name"], "wait_agent");
        stream.write_events(&mut downstream, events).await.unwrap();
        assert!(
            stream
                .tool_delta(0, None, Some(suffix), None, None)
                .unwrap()
                .is_empty()
        );
        let result = stream.finish(&mut downstream, None, None).await;
        assert_eq!(result.is_ok(), valid, "suffix={suffix}, result={result:?}");
        if valid {
            let terminal = loop {
                let message = tokio::time::timeout(Duration::from_secs(2), peer.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                let WebSocketMessage::Text(text) = message else {
                    panic!("expected downstream JSON text frame");
                };
                let event: Value = serde_json::from_str(text.as_str()).unwrap();
                if responses_event_is_terminal(&event) {
                    break event;
                }
            };
            assert_eq!(terminal["type"], "response.completed");
            assert_eq!(terminal["response"]["output"][0]["name"], "wait_agent");
            assert_eq!(terminal["response"]["output"][0]["namespace"], "agents");
            assert_eq!(terminal["response"]["output"][0]["arguments"], "{}");
        }
    }
}

#[test]
fn namespace_streaming_restores_added_and_done_items_after_complete_name() {
    let converted = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"hello",
        "tools":[{"type":"namespace","name":"fs","tools":[
            {"type":"function","name":"read","parameters":{"type":"object","properties":{}}}
        ]}]
    }))
    .unwrap();
    let upstream_name = converted.body["tools"][0]["function"]["name"]
        .as_str()
        .unwrap();
    let split = 5;
    let mut stream = ResponsesSseState::new("provider-model", &converted.tool_bridge);

    let first = stream
        .tool_delta(
            0,
            Some("call-stream"),
            Some(&upstream_name[..split]),
            Some("{"),
            None,
        )
        .unwrap();
    assert!(first.is_empty());

    let second = stream
        .tool_delta(
            0,
            None,
            Some(&upstream_name[split..]),
            Some("\"path\":\"a.txt\"}"),
            None,
        )
        .unwrap();
    assert_eq!(second[0]["type"], "response.output_item.added");
    assert_eq!(second[0]["item"]["name"], "read");
    assert_eq!(second[0]["item"]["namespace"], "fs");
    assert_eq!(second[1]["delta"], "{\"path\":\"a.txt\"}");

    let done = stream_tool_item(stream.tools.get(&0).unwrap()).unwrap();
    assert_eq!(done["name"], "read");
    assert_eq!(done["namespace"], "fs");
    assert_eq!(done["arguments"], "{\"path\":\"a.txt\"}");
}

#[test]
fn streaming_waits_for_a_complete_declared_function_name() {
    let converted = responses_to_chat_completions_request(&json!({
        "model":"provider-model",
        "input":"hello",
        "tools":[
            {"type":"function","name":"look","parameters":{"type":"object"}},
            {"type":"function","name":"lookup","parameters":{"type":"object"}}
        ]
    }))
    .unwrap();
    let mut stream = ResponsesSseState::new("provider-model", &converted.tool_bridge);

    let first = stream
        .tool_delta(0, Some("call-stream"), Some("look"), None, None)
        .unwrap();
    assert!(first.is_empty());

    let second = stream
        .tool_delta(0, None, Some("up"), Some("{}"), None)
        .unwrap();
    assert_eq!(second[0]["type"], "response.output_item.added");
    assert_eq!(second[0]["item"]["name"], "lookup");
    assert_eq!(second[1]["delta"], "{}");
}

#[tokio::test]
async fn adapted_websocket_json_replay_preserves_tool_call_for_the_next_turn() {
    let (config, provider, _) = router_config("http://127.0.0.1:9/v1".into());
    let snapshot = RouterSnapshot::from_config(&config);
    let route = &snapshot.routes[&provider];
    for (protocol, body) in [
        (
            ProtocolBridge::ResponsesToChatCompletions,
            json!({
                "id":"chatcmpl-provider","choices":[{"message":{"tool_calls":[{
                    "id":"call-1","type":"function","function":{"name":"lookup","arguments":"{}"}
                }]}, "finish_reason":"tool_calls"}]
            }),
        ),
        (
            ProtocolBridge::ResponsesToAnthropicMessages,
            json!({
                "type":"message","content":[{"type":"tool_use","id":"call-1","name":"lookup","input":{}}]
            }),
        ),
    ] {
        let (socket, mut peer) = local_websocket_pair().await;
        let mut downstream = WebSocketResponsesDownstream::new(socket);
        downstream
            .prepare_adapted_response_context(&mut json!({"input":"hello"}))
            .unwrap();
        let response = tokio_tungstenite::tungstenite::http::Response::builder()
            .header("content-type", "application/json")
            .body(reqwest::Body::from(body.to_string()))
            .unwrap()
            .into();
        write_adapted_upstream_as_responses(
            &mut downstream,
            response,
            protocol,
            "model",
            true,
            route,
            &ResponsesToolBridge::default(),
        )
        .await
        .unwrap();
        let terminal = loop {
            let frame = tokio::time::timeout(Duration::from_secs(2), peer.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let event: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
            if responses_event_is_terminal(&event) {
                break event;
            }
        };
        assert_eq!(terminal["type"], "response.completed");
        let mut retry = json!({
            "previous_response_id":terminal["response"]["id"],
            "input":[{"type":"function_call_output","call_id":"call-1","output":"ok"}],
        });
        assert!(
            downstream
                .prepare_adapted_response_context(&mut retry)
                .unwrap()
        );
        assert_eq!(retry["input"][0], "hello");
        assert_eq!(retry["input"][1], terminal["response"]["output"][0]);
        assert_eq!(retry["input"][1]["call_id"], "call-1");
        assert_eq!(retry["input"][2]["output"], "ok");
    }
}

#[tokio::test]
async fn streaming_finish_preserves_buffered_function_call_and_continuation_history() {
    for incomplete_reason in [None, Some("max_output_tokens")] {
        let mut request = json!({
            "model":"provider-model",
            "input":[{"role":"user","content":"read the file"}],
            "tools":[{"type":"function","name":"read_file","parameters":{"type":"object"}}]
        });
        let converted = responses_to_chat_completions_request(&request).unwrap();
        let (socket, mut peer) = local_websocket_pair().await;
        let mut downstream = WebSocketResponsesDownstream::new(socket);
        assert!(
            !downstream
                .prepare_adapted_response_context(&mut request)
                .unwrap()
        );
        let mut stream = ResponsesSseState::new("provider-model", &converted.tool_bridge);
        stream.start(&mut downstream).await.unwrap();
        let events = stream
            .tool_delta(
                0,
                Some("call-buffered-read"),
                Some("read"),
                Some("{\"path\":\"a.txt\"}"),
                None,
            )
            .unwrap();
        assert!(events.is_empty());
        stream
            .finish(&mut downstream, None, incomplete_reason)
            .await
            .unwrap();

        let mut received = Vec::new();
        let terminal = loop {
            let message = tokio::time::timeout(Duration::from_secs(2), peer.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let WebSocketMessage::Text(text) = message else {
                panic!("expected downstream JSON text frame");
            };
            let event: Value = serde_json::from_str(text.as_str()).unwrap();
            let terminal = responses_event_is_terminal(&event);
            received.push(event);
            if terminal {
                break received.last().unwrap();
            }
        };
        assert_eq!(
            terminal["type"],
            if incomplete_reason.is_some() {
                "response.incomplete"
            } else {
                "response.completed"
            }
        );
        let output = terminal["response"]["output"].as_array().unwrap();
        assert_eq!(output.len(), 1);
        let call = &output[0];
        assert_eq!(call["type"], "function_call");
        assert_eq!(call["name"], "read");
        assert_eq!(call["call_id"], "call-buffered-read");
        assert_eq!(call["arguments"], "{\"path\":\"a.txt\"}");
        for kind in ["response.output_item.added", "response.output_item.done"] {
            let items = received
                .iter()
                .filter(|event| event["type"] == kind)
                .collect::<Vec<_>>();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0]["output_index"], 0);
            assert_eq!(items[0]["item"]["id"], call["id"]);
            assert_eq!(items[0]["item"]["call_id"], call["call_id"]);
        }
        assert_eq!(
            downstream
                .adapted_history
                .last
                .as_ref()
                .unwrap()
                .1
                .last()
                .map(Arc::as_ref),
            Some(call)
        );

        let mut continuation = json!({
            "model":"provider-model",
            "previous_response_id":terminal["response"]["id"],
            "tools":request["tools"],
            "input":[{
                "type":"function_call_output",
                "call_id":"call-buffered-read",
                "output":"file contents"
            }]
        });
        assert!(
            downstream
                .prepare_adapted_response_context(&mut continuation)
                .unwrap()
        );
        let chat = responses_to_chat_completions_request(&continuation).unwrap();
        let messages = chat.body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(messages[1]["tool_calls"].as_array().unwrap().len(), 1);
        assert_eq!(messages[1]["tool_calls"][0]["id"], "call-buffered-read");
        assert_eq!(messages[1]["tool_calls"][0]["function"]["name"], "read");
        assert_eq!(messages[2]["role"], "tool");
        assert_eq!(
            messages[2]["tool_call_id"],
            messages[1]["tool_calls"][0]["id"]
        );
        assert_eq!(messages[2]["content"], "file contents");
    }
}

#[test]
fn usage_adapters_never_invent_totals_for_invalid_or_partial_counts() {
    for usage in [
        json!({"input_tokens":"12","output_tokens":3}),
        json!({"input_tokens":12,"output_tokens":-1}),
        json!({"input_tokens":12}),
        json!({"input_tokens":u64::MAX,"output_tokens":1}),
    ] {
        assert!(sse_chat::chat_usage_to_responses_usage(&usage).is_none());
        assert!(
            anthropic_usage_to_responses_usage(&usage, AnthropicInputTokens::Uncached).is_none()
        );
    }
    let too_large = json!({"input_tokens":1,"cache_read_input_tokens":u64::MAX,"output_tokens":0});
    assert!(
        anthropic_usage_to_responses_usage(&too_large, AnthropicInputTokens::Uncached).is_none()
    );
    let chat = sse_chat::chat_usage_to_responses_usage(&json!({
        "prompt_tokens":null,"input_tokens":12,"completion_tokens":3,
        "prompt_tokens_details":{},"input_tokens_details":{"cached_tokens":0}
    }))
    .unwrap();
    assert_eq!(chat["total_tokens"], 15);
    assert_eq!(chat["input_tokens_details"]["cached_tokens"], 0);
    assert!(
        chat.pointer("/output_tokens_details/reasoning_tokens")
            .is_none()
    );
}

#[test]
fn invalid_reported_chat_detail_cannot_turn_into_an_estimated_bill() {
    for field in [
        json!({"total_tokens":-1}),
        json!({"prompt_tokens_details":{"cached_tokens":-1}}),
        json!({"completion_tokens_details":{"reasoning_tokens":"3"}}),
        json!({"input_tokens_details":[]}),
    ] {
        let mut usage = json!({"prompt_tokens":100, "completion_tokens":20});
        usage
            .as_object_mut()
            .unwrap()
            .extend(field.as_object().unwrap().clone());
        assert!(chat_usage_to_responses_usage(&usage).is_none());
        let mut stream = ChatSseAccumulator::new("test");
        stream
            .ingest(&json!({"choices":[{"delta":{"content":"ok"}}], "usage":{"prompt_tokens":1}}))
            .unwrap();
        stream.ingest(&json!({"choices":[],"usage":usage})).unwrap();
        let probe = RouteRequestLogProbe::detached_test_probe();
        stream.usage.report_invalid(Some(&probe));
        assert_eq!(
            probe.projected_metadata_for_test().2.as_deref(),
            Some("invalid_token_usage")
        );
        let response =
            chat_completion_to_responses_body(stream.into_chat_completion(true).unwrap(), "test")
                .unwrap();
        assert_eq!(response["output_text"], "ok");
        assert!(response.get("usage").is_none());
    }
}

#[test]
fn fragmented_chat_usage_merges_only_reported_counts_before_conversion() {
    let body = concat!(
        r#"data: {"choices":[{"delta":{"content":"ok"}}],"usage":{"prompt_tokens":12,"completion_tokens":0,"total_tokens":12,"prompt_tokens_details":{"cached_tokens":5}}}"#,
        "\n\n",
        r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":null,"completion_tokens":3,"prompt_tokens_details":{"cache_write_tokens":2}}}"#,
        "\n\n",
        "data: [DONE]\n\n",
    );
    let chat = parse_chat_completion_sse_bytes(body.as_bytes(), "demo").unwrap();
    let response = chat_completion_to_responses_body(chat, "demo").unwrap();
    assert_eq!(response["usage"]["total_tokens"], 15);
    assert_eq!(response["usage"]["input_tokens"], 12);
    assert_eq!(
        response["usage"]["input_tokens_details"]["cached_tokens"],
        5
    );
    assert_eq!(
        response["usage"]["input_tokens_details"]["cache_write_tokens"],
        2
    );
}

#[test]
fn fragmented_chat_usage_uses_latest_count_across_aliases() {
    let first = json!({
        "choices": [{"delta": {"content": "ok"}}],
        "usage": {
            "prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12,
            "prompt_tokens_details": {"cached_tokens": 5, "cache_write_tokens": 2},
            "completion_tokens_details": {"reasoning_tokens": 2}
        }
    });
    for (usage, total) in [
        (json!({"input_tokens": 8, "output_tokens": 1}), 9),
        (
            json!({"inputTokens": 8, "outputTokens": 1, "totalTokens": 11}),
            11,
        ),
    ] {
        let mut last = json!({"choices": [{"delta": {}, "finish_reason": "stop"}], "usage": usage});
        last["usage"]["cached_input_tokens"] = json!(0);
        last["usage"]["reasoning_tokens"] = json!(1);
        let body = format!("data: {first}\n\ndata: {last}\n\ndata: [DONE]\n\n");
        let chat = parse_chat_completion_sse_bytes(body.as_bytes(), "demo").unwrap();
        let response = chat_completion_to_responses_body(chat, "demo").unwrap();
        assert_eq!(
            response["usage"],
            json!({
                "input_tokens": 8, "output_tokens": 1, "total_tokens": total,
                "input_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 2},
                "output_tokens_details": {"reasoning_tokens": 1}
            })
        );
    }
}

#[test]
fn request_log_adapters_preserve_cache_write_usage_and_missing_values() {
    for writes in [None, Some(0_u64), Some(7)] {
        for protocol in ["chat", "anthropic"] {
            let response = if protocol == "chat" {
                chat_completion_to_responses_body(json!({
                    "choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":20,"completion_tokens":2,
                        "prompt_tokens_details":{"cached_tokens":3,"cache_write_tokens":writes}}
                }), "test-model").unwrap()
            } else {
                anthropic_message_to_responses_body(
                    &json!({
                        "content":[{"type":"text","text":"ok"}], "stop_reason":"end_turn",
                        "usage":{"input_tokens":10,"output_tokens":2,
                            "cache_read_input_tokens":3,"cache_creation_input_tokens":writes}
                    }),
                    "test-model",
                )
                .unwrap()
            };
            let details = &response["usage"]["input_tokens_details"];
            assert_eq!(
                details.get("cache_write_tokens").and_then(Value::as_u64),
                writes
            );
            assert_eq!(
                details.get("cache_write_tokens").is_some(),
                writes.is_some()
            );
            let probe = RouteRequestLogProbe::detached_test_probe();
            let mut projector = RequestLogMetadataProjector::default();
            let event = format!(
                "data: {}\n\n",
                json!({"type":"response.completed","response":response})
            );
            for chunk in event.as_bytes().chunks(3) {
                projector.observe(chunk, &probe, Instant::now()).unwrap();
            }
            assert_eq!(
                probe.token_usage_for_test().cache_creation_input_tokens,
                writes
            );
        }
    }
    for field in [
        "cache_creation_input_tokens",
        "cache_creation_tokens",
        "cache_write_input_tokens",
    ] {
        let mut usage = json!({"input_tokens":20,"output_tokens":2});
        usage[field] = json!(7);
        let converted = sse_chat::chat_usage_to_responses_usage(&usage).unwrap();
        assert_eq!(converted["input_tokens_details"]["cache_write_tokens"], 7);
        usage["input_tokens_details"] = json!({"cache_write_tokens":0});
        assert_eq!(
            sse_chat::chat_usage_to_responses_usage(&usage).unwrap()["input_tokens_details"]["cache_write_tokens"],
            0
        );
    }
}

#[test]
fn chat_response_converts_parallel_tools_and_usage_to_responses() {
    let responses = chat_completion_to_responses_body(
        json!({
            "id": "chatcmpl-1",
            "created": 123,
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "checking",
                    "tool_calls": [
                        {"id":"call-a","type":"function","function":{"name":"first","arguments":"{\"a\":1}"}},
                        {"id":"call-b","type":"function","function":{"name":"second","arguments":"{\"b\":2}"}}
                    ]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {
                "prompt_tokens": 10,
                "completion_tokens": 5,
                "total_tokens": 15,
                "prompt_tokens_details": {"cached_tokens": 3},
                "completion_tokens_details": {"reasoning_tokens": 2}
            }
        }),
        "provider-model",
    )
    .unwrap();

    assert_eq!(responses["id"], "chatcmpl-1");
    assert_eq!(responses["model"], "provider-model");
    assert_eq!(responses["output"][0]["content"][0]["text"], "checking");
    assert_eq!(responses["output"][1]["type"], "function_call");
    assert_eq!(responses["output"][1]["call_id"], "call-a");
    assert_eq!(responses["output"][2]["name"], "second");
    assert_eq!(responses["usage"]["input_tokens"], 10);
    assert_eq!(
        responses["usage"]["input_tokens_details"]["cached_tokens"],
        3
    );
    assert_eq!(
        responses["usage"]["output_tokens_details"]["reasoning_tokens"],
        2
    );
}

#[test]
fn responses_request_converts_messages_images_tools_and_results_to_anthropic() {
    let anthropic = responses_to_anthropic_messages_body(&json!({
        "model":"claude-sonnet-test",
        "instructions":"Be concise",
        "input":[
            {
                "type":"message",
                "role":"user",
                "content":[
                    {"type":"input_text","text":"inspect"},
                    {"type":"input_image","image_url":"data:image/png;base64,aGVsbG8="}
                ]
            },
            {"type":"function_call","call_id":"call-1","name":"lookup","arguments":"{\"q\":1}"},
            {"type":"function_call_output","call_id":"call-1","output":"done"}
        ],
        "tools":[{
            "type":"function",
            "name":"lookup",
            "description":"lookup data",
            "parameters":{"type":"object","properties":{"q":{"type":"number"}}}
        }],
        "tool_choice":{"type":"function","name":"lookup"},
        "parallel_tool_calls":false,
        "reasoning":{"effort":"high"},
        "max_output_tokens":2048,
        "stream":true
    }))
    .unwrap();

    assert_eq!(
        anthropic["system"],
        json!([{"type":"text","text":"Be concise","cache_control":{"type":"ephemeral"}}])
    );
    assert_eq!(anthropic["model"], "claude-sonnet-test");
    assert_eq!(anthropic["max_tokens"], 2048);
    assert_eq!(anthropic["messages"][0]["role"], "user");
    assert_eq!(
        anthropic["messages"][0]["content"][1]["source"]["type"],
        "base64"
    );
    assert_eq!(anthropic["messages"][1]["content"][0]["type"], "tool_use");
    assert_eq!(anthropic["messages"][1]["content"][0]["input"]["q"], 1);
    assert_eq!(
        anthropic["messages"][2]["content"][0]["type"],
        "tool_result"
    );
    assert_eq!(anthropic["tools"][0]["name"], "lookup");
    assert_eq!(anthropic["tools"][0]["input_schema"]["type"], "object");
    assert_eq!(anthropic["tool_choice"]["type"], "tool");
    assert_eq!(anthropic["tool_choice"]["name"], "lookup");
    assert_eq!(anthropic["tool_choice"]["disable_parallel_tool_use"], true);
    assert_eq!(anthropic["output_config"]["effort"], "high");
    assert_eq!(anthropic["stream"], true);
    assert_eq!(
        anthropic["messages"][2]["content"][0]["cache_control"],
        json!({"type":"ephemeral"})
    );
    assert!(anthropic["tools"][0].get("cache_control").is_none());
    assert_eq!(anthropic.to_string().matches("cache_control").count(), 2);
}

#[test]
fn anthropic_prompt_cache_marks_tools_without_system_and_skips_empty_text() {
    let mut anthropic = json!({
        "tools":[{"name":"a"},{"name":"b"}],
        "messages":[
            {"role":"user","content":[{"type":"text","text":"first"}]},
            {"role":"assistant","content":[
                {"type":"text","text":"answer"},
                {"type":"thinking","thinking":"private"},
                {"type":"text","text":""}
            ]}
        ]
    });
    mark_anthropic_prompt_cache(anthropic.as_object_mut().unwrap());
    assert!(anthropic.get("system").is_none());
    assert!(anthropic["tools"][0].get("cache_control").is_none());
    assert_eq!(anthropic["tools"][1]["cache_control"]["type"], "ephemeral");
    let tail = &anthropic["messages"][1]["content"];
    assert_eq!(tail[0]["cache_control"]["type"], "ephemeral");
    assert!(tail[1].get("cache_control").is_none());
    assert!(tail[2].get("cache_control").is_none());
    assert!(
        anthropic["messages"][0]["content"][0]
            .get("cache_control")
            .is_none()
    );
}

#[test]
fn anthropic_prompt_cache_keeps_the_prefix_byte_stable_across_turns() {
    let turn = |input: Value| {
        responses_to_anthropic_messages_body(&json!({
            "model":"claude-sonnet-test",
            "instructions":"rules",
            "input":input,
            "tools":[{"type":"function","name":"lookup","parameters":{"type":"object"}}]
        }))
        .unwrap()
    };
    let first = turn(json!([{"role":"user","content":"look"}]));
    let second = turn(json!([
        {"role":"user","content":"look"},
        {"type":"function_call","call_id":"c1","name":"lookup","arguments":"{}"},
        {"type":"function_call_output","call_id":"c1","output":"found"}
    ]));
    // 第二轮的工具、系统提示和首条消息必须与第一轮逐字一致（除去标记本身）。
    assert_eq!(first["system"], second["system"]);
    assert_eq!(first["tools"], second["tools"]);
    let mut first_message = first["messages"][0].clone();
    first_message["content"][0]
        .as_object_mut()
        .unwrap()
        .remove("cache_control");
    assert_eq!(first_message, second["messages"][0]);
    assert_eq!(
        second["messages"][2]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
}

#[tokio::test]
async fn omitted_high_effort_output_limit_reaches_every_upstream_protocol() {
    let cases = [
        (
            crate::config::UPSTREAM_PROTOCOL_OPENAI_RESPONSES,
            "claude-opus-5",
            "high",
            None,
            "/v1/responses",
            "max_output_tokens",
            Some(64_000_u64),
        ),
        (
            crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS,
            "claude-opus-5",
            "ultra",
            None,
            "/v1/chat/completions",
            "max_tokens",
            Some(64_000),
        ),
        (
            crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES,
            "claude-opus-5",
            "xhigh",
            None,
            "/v1/messages",
            "max_tokens",
            Some(64_000),
        ),
        (
            crate::config::UPSTREAM_PROTOCOL_OPENAI_RESPONSES,
            "provider-model",
            "high",
            None,
            "/v1/responses",
            "max_output_tokens",
            None,
        ),
        (
            crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS,
            "claude-opus-5",
            "high",
            Some(2048_u64),
            "/v1/chat/completions",
            "max_tokens",
            Some(2048),
        ),
        (
            crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES,
            "claude-3-5-sonnet",
            "high",
            None,
            "/v1/messages",
            "max_tokens",
            Some(DEFAULT_ANTHROPIC_MAX_TOKENS),
        ),
        (
            crate::config::UPSTREAM_PROTOCOL_OPENAI_RESPONSES,
            "claude-opus-5",
            "medium",
            None,
            "/v1/responses",
            "max_output_tokens",
            None,
        ),
    ];
    for (protocol, model, effort, explicit_limit, path, field, expected) in cases {
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let upstream_address = upstream.local_addr().unwrap();
        let protocol_name = protocol.to_string();
        let upstream_task = tokio::spawn(async move {
            let (mut stream, _) = upstream.accept().await.unwrap();
            let request = read_http_request(&mut stream).await.unwrap();
            let body = serde_json::from_slice::<Value>(&request.body).unwrap();
            let response = if protocol_name == crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES {
                json!({
                    "id":"msg-1",
                    "type":"message",
                    "role":"assistant",
                    "model":"claude",
                    "content":[{"type":"text","text":"ok"}],
                    "stop_reason":"end_turn"
                })
            } else if protocol_name == crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS {
                json!({
                    "id":"chatcmpl-1",
                    "choices":[{
                        "index":0,
                        "message":{"role":"assistant","content":"ok"},
                        "finish_reason":"stop"
                    }]
                })
            } else {
                json!({"id":"resp-1","object":"response","status":"completed","output":[]})
            };
            write_json_response(&mut stream, 200, &response)
                .await
                .unwrap();
            (request.path, body)
        });
        let (mut config, provider_id, _) = router_config(format!("http://{upstream_address}/v1"));
        config.profiles[0].upstream_protocol = protocol.into();
        config.profiles[0].normalize();
        config
            .selected_models_by_provider
            .insert(provider_id.clone(), vec![model.to_string()]);
        let router = LocalRouter::start(&config).await.unwrap();
        let endpoint = router.endpoint();
        let mut request = json!({
            "model": model_alias(&provider_id, model),
            "input": "hello",
            "reasoning": {"effort": effort}
        });
        if let Some(limit) = explicit_limit {
            request["max_output_tokens"] = json!(limit);
        }
        let response = test_http_client()
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .json(&request)
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            reqwest::StatusCode::OK,
            "{protocol} {model} {effort}"
        );
        let (actual_path, body) = upstream_task.await.unwrap();
        assert_eq!(actual_path, path, "{protocol}");
        assert_eq!(
            body.get(field).and_then(Value::as_u64),
            expected,
            "{protocol} {model} {effort} {body}"
        );
        router.stop().await.unwrap();
    }
}

#[test]
fn removed_minimal_effort_still_maps_to_low_for_anthropic() {
    // `minimal` 已不再是界面档位，但旧会话和自定义档位的 value 仍可能带上它；
    // 它必须继续按最低推理强度处理，而不是落到默认的高强度。
    for effort in ["minimal", "MINIMAL", " minimal "] {
        let anthropic = responses_to_anthropic_messages_body(&json!({
            "model":"claude-sonnet-test",
            "input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}],
            "reasoning":{"effort":effort}
        }))
        .unwrap();
        assert_eq!(anthropic["output_config"]["effort"], "low", "{effort}");
    }
}

#[test]
fn anthropic_response_converts_text_tools_and_cache_usage_to_responses() {
    let responses = anthropic_message_to_responses_body(
        &json!({
            "id":"msg-anthropic",
            "type":"message",
            "role":"assistant",
            "model":"claude-sonnet-test",
            "content":[
                {"type":"thinking","thinking":"must stay private"},
                {"type":"text","text":"checking"},
                {"type":"tool_use","id":"tool-1","name":"lookup","input":{"q":1}}
            ],
            "stop_reason":"tool_use",
            "usage":{
                "input_tokens":10,
                "cache_creation_input_tokens":2,
                "cache_read_input_tokens":3,
                "output_tokens":5
            }
        }),
        "fallback-model",
    )
    .unwrap();

    assert_eq!(responses["model"], "claude-sonnet-test");
    assert_eq!(responses["output_text"], "checking");
    assert_eq!(responses["output"][0]["content"][0]["text"], "checking");
    assert_eq!(responses["output"][1]["type"], "function_call");
    assert_eq!(responses["output"][1]["call_id"], "tool-1");
    assert_eq!(responses["output"][1]["arguments"], "{\"q\":1}");
    assert!(!responses.to_string().contains("must stay private"));
    assert_eq!(responses["usage"]["input_tokens"], 15);
    assert_eq!(
        responses["usage"]["input_tokens_details"]["cached_tokens"],
        3
    );
    assert_eq!(responses["usage"]["total_tokens"], 20);
}

#[test]
fn anthropic_sse_accumulates_text_tool_arguments_and_usage() {
    let sse = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-stream\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-test\",\"content\":[],\"usage\":{\"input_tokens\":4}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hello\"}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"tool-stream\",\"name\":\"lookup\",\"input\":{}}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"q\\\":1}\"}}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":3}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
    );

    let message = parse_anthropic_message_sse_bytes(sse.as_bytes(), "fallback").unwrap();
    let responses = anthropic_message_to_responses_body(&message, "fallback").unwrap();

    assert_eq!(responses["output_text"], "hello");
    assert_eq!(responses["output"][1]["call_id"], "tool-stream");
    assert_eq!(responses["output"][1]["arguments"], "{\"q\":1}");
    assert_eq!(responses["usage"]["input_tokens"], 4);
    assert_eq!(responses["usage"]["output_tokens"], 3);
}

#[tokio::test]
async fn anthropic_refusal_text_matches_across_json_buffered_and_streamed_responses() {
    for (block, expected) in [
        (
            json!({"type":"refusal","refusal":null,"text":"fallback"}),
            "fallback",
        ),
        (
            json!({"type":"refusal","refusal":"primary","text":"other"}),
            "primary",
        ),
    ] {
        let event = json!({"type":"content_block_start","index":0,"content_block":block});
        let body = format!("data: {event}\n\ndata: {{\"type\":\"message_stop\"}}\n\n");
        let buffered = parse_anthropic_message_sse_bytes(body.as_bytes(), "model").unwrap();
        let direct = json!({"content":[block]});
        for message in [buffered, direct] {
            let response = anthropic_message_to_responses_body(&message, "model").unwrap();
            assert_eq!(response["output"][0]["content"][0]["refusal"], expected);
        }
        let bridge = ResponsesToolBridge::default();
        let mut state = ResponsesSseState::new("model", &bridge);
        let mut sink = BufferedTestDownstream::default();
        emit_anthropic_stream_event(&mut state, &mut sink, &event)
            .await
            .unwrap();
        state.finish(&mut sink, None, None).await.unwrap();
        assert_eq!(
            response_output(&sink.events)[0]["content"][0]["refusal"],
            expected
        );
    }
}

#[tokio::test]
async fn anthropic_sse_rejects_malformed_and_misdirected_tool_deltas() {
    let (config, provider, _) = router_config("http://127.0.0.1:9/v1".into());
    let snapshot = RouterSnapshot::from_config(&config);
    let route = &snapshot.routes[&provider];
    let bridge = ResponsesToolBridge::default();
    let start = json!({"type":"content_block_start","index":3,"content_block":{
        "type":"tool_use","id":"call-first","name":"lookup","input":{}
    }});
    for (bad, field) in [
        (
            json!({"type":"content_block_delta","index":3,"delta":{"type":"input_json_delta","partial_json":{"query":"private-value"}}}),
            "partial_json",
        ),
        (
            json!({"type":"content_block_delta","index":3,"delta":{"type":"text_delta","text":"private-value"}}),
            "text_delta",
        ),
        (
            json!({"type":"content_block_start","index":3,"content_block":{"type":"tool_use","id":"private-id","name":"other","input":{}}}),
            "content_block_start",
        ),
        (
            json!({"type":"content_block_delta","index":4,"delta":{"type":"text_delta","text":42}}),
            "text_delta",
        ),
        (
            json!({"type":"content_block_start","index":4,"content_block":{"type":"text","text":false}}),
            "text",
        ),
        (
            json!({"type":"content_block_start","index":4,"content_block":{"type":"refusal","refusal":false,"text":"private-value"}}),
            "refusal",
        ),
    ] {
        let body =
            format!("data: {start}\n\ndata: {bad}\n\ndata: {{\"type\":\"message_stop\"}}\n\n");
        let error = parse_anthropic_message_sse_bytes(body.as_bytes(), "model").unwrap_err();
        assert!(error.to_string().contains(field), "{error:#}");
        assert!(!error.to_string().contains("private-"));
        let response = tokio_tungstenite::tungstenite::http::Response::builder()
            .header("content-type", "text/event-stream")
            .body(reqwest::Body::from(body))
            .unwrap()
            .into();
        let prepared = prepare_upstream_response(response, "test", None)
            .await
            .unwrap();
        let mut sink = BufferedTestDownstream::default();
        let error = stream_adapted_as_responses(
            &mut sink,
            prepared,
            ProtocolBridge::ResponsesToAnthropicMessages,
            "model",
            route,
            &bridge,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains(field), "{error:#}");
        assert_eq!(sink.events.last().unwrap()["type"], "response.failed");
        assert!(
            !sink
                .events
                .iter()
                .any(|e| e["type"] == "response.output_item.done")
        );
        assert!(
            !serde_json::to_string(&sink.events)
                .unwrap()
                .contains("private-")
        );
    }
}

#[test]
fn upstream_error_summary_extracts_context_and_redacts_route_credentials() {
    let (config, provider_id, _) = router_config("https://relay.example/v1".into());
    let snapshot = RouterSnapshot::from_config(&config);
    let route = snapshot.routes.get(&provider_id).unwrap();
    let original = "  <html>\n  gateway error: Bearer sk-upstream\n</html>\n";
    assert_eq!(
        redact_upstream_error_text(original, route),
        "  <html>\n  gateway error: ***\n</html>\n"
    );
    let summary = upstream_error_summary(
        &json!({
            "error": {
                "message":"image is too large for sk-upstream\nplease resize it",
                "type":"invalid_request_error",
                "code":"image_too_large"
            }
        }),
        route,
    );

    assert_eq!(
        summary.message.as_deref(),
        Some("image is too large for *** please resize it")
    );
    assert_eq!(summary.error_type.as_deref(), Some("invalid_request_error"));
    assert_eq!(summary.code.as_deref(), Some("image_too_large"));
    assert_eq!(
        upstream_error_detail(&summary).as_deref(),
        Some(
            "image is too large for *** please resize it（类型：invalid_request_error；代码：image_too_large）"
        )
    );
}

fn unsupported_image_validation_error() -> Value {
    json!({
        "error": {
            "message": [{
                "type": "value_error",
                "loc": ["body"],
                "msg": "Value error, Image inputs are not supported for this model",
                "ctx": {"error": "Image inputs are not supported for this model"}
            }],
            "type": "invalid_request_error",
            "param": null,
            "code": "invalid_request_error"
        }
    })
}

#[test]
fn upstream_error_summary_explains_unsupported_image_validation_errors() {
    let (config, provider_id, _) = router_config("https://relay.example/v1".into());
    let snapshot = RouterSnapshot::from_config(&config);
    let route = snapshot.routes.get(&provider_id).unwrap();
    let summary = upstream_error_summary(&unsupported_image_validation_error(), route);

    let message = summary.message.as_deref().unwrap();
    assert!(message.contains("当前模型不支持图片输入"));
    assert!(message.contains("请切换到支持图片的模型"));
    assert!(message.contains("会话历史中的图片或截图也可能导致此错误"));
    assert!(message.contains("Value error, Image inputs are not supported for this model"));
    assert!(message.chars().count() <= 512);
    assert_eq!(summary.error_type.as_deref(), Some("invalid_request_error"));
    assert_eq!(summary.code.as_deref(), Some("invalid_request_error"));
}

#[test]
fn upstream_error_summary_bounds_and_redacts_validation_messages_only() {
    let (config, provider_id, _) = router_config("https://relay.example/v1".into());
    let snapshot = RouterSnapshot::from_config(&config);
    let route = snapshot.routes.get(&provider_id).unwrap();
    let details = json!([
        {"msg": null, "input": "private-input"},
        {"msg": " \n ", "ctx": {"error": "private-context"}},
        {"msg": {"nested": "private-nested-message"}},
        {
            "msg": "missing field for Bearer sk-upstream\nplease correct it",
            "loc": ["private-location"],
            "input": "private-input",
            "ctx": {"error": "private-context"}
        },
        {"msg": "invalid field for sk-upstream"}
    ]);
    for pointer in [
        "/response/error/message",
        "/error/error/message",
        "/error/message",
        "/message",
        "/detail",
    ] {
        let mut value = json!({
            "response": {"error": {"message": null}},
            "error": {"error": {"message": null}, "message": null},
            "message": null,
            "detail": null
        });
        *value.pointer_mut(pointer).unwrap() = details.clone();
        let summary = upstream_error_summary(&value, route);
        assert_eq!(
            summary.message.as_deref(),
            Some("missing field for *** please correct it；invalid field for ***"),
            "{pointer}"
        );
    }
    let summary = upstream_error_summary(
        &json!({"error": {"message": [
            {"msg": format!("Bearer sk-upstream {}", "错误".repeat(600))},
            {"msg": "private-trailing-message"}
        ]}}),
        route,
    );
    let message = summary.message.unwrap();
    assert!(message.starts_with("*** "));
    assert_eq!(message.chars().count(), 512);
    assert!(message.ends_with('…'));
    assert!(!message.contains("sk-upstream"));
    assert!(!message.contains("private-trailing-message"));
}

#[test]
fn upstream_error_summary_does_not_misclassify_image_constraints() {
    let (config, provider_id, _) = router_config("https://relay.example/v1".into());
    let snapshot = RouterSnapshot::from_config(&config);
    let route = snapshot.routes.get(&provider_id).unwrap();
    for message in [
        "Image is too large",
        "Image format is not supported for this model",
        "Image inputs larger than 20 MB are not supported for this model",
        "This model does not support images larger than 20 MB",
        "This model does not support image inputs in this format",
        "Image inputs are not supported for this model at this resolution",
        "Too many image inputs",
        "Unknown model",
    ] {
        for body in [
            json!({"error": {"message": message}}),
            json!({"error": {"message": [{"msg": message}]}}),
        ] {
            let summary = upstream_error_summary(&body, route);
            assert_eq!(summary.message.as_deref(), Some(message));
        }
    }
    assert_eq!(
        upstream_error_summary(&json!({"detail": "ordinary upstream failure"}), route)
            .message
            .as_deref(),
        Some("ordinary upstream failure")
    );
    assert!(
        upstream_error_summary(
            &json!({"error": {"message": [{"input": "private-input"}]}}),
            route,
        )
        .message
        .is_none()
    );
}

#[tokio::test]
async fn upstream_image_input_failure_messages_cover_http_stream_and_websocket() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = unsupported_image_validation_error().to_string();
        stream
            .write_all(
                format!(
                    "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        serde_json::from_slice::<Value>(&request.body).unwrap()
    });
    let (config, provider_id, model) = router_config(format!("http://{address}/v1"));
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let response = test_http_client_builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model": model_alias(&provider_id, &model),
            "stream": false,
            "input": [{"role": "user", "content": [
                {"type": "input_image", "image_url": "data:image/png;base64,aGVsbG8="}
            ]}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
    let http_body = response.text().await.unwrap();
    let sent = upstream_task.await.unwrap();
    router.stop().await.unwrap();
    assert_eq!(sent["model"], model);
    assert_eq!(sent["input"][0]["content"][0]["type"], "input_image");

    let snapshot = RouterSnapshot::from_config(&config);
    let route = snapshot.routes.get(&provider_id).unwrap();
    let failure = streaming_response_failure(
        &UpstreamStreamFailure(unsupported_image_validation_error()).into(),
        route,
        None,
    );
    assert_eq!(failure.code, "upstream_stream_error");
    assert_eq!(
        failure.event["response"]["error"]["codey"]["upstreamCode"],
        "invalid_request_error"
    );
    assert!(failure.retry_advice.is_none());
    let mut websocket_event = unsupported_image_validation_error();
    annotate_upstream_websocket_failure(
        &mut websocket_event,
        route,
        &model,
        "wss://relay.example/v1/responses",
    );
    for message in [
        http_body.as_str(),
        failure.event["response"]["error"]["message"]
            .as_str()
            .unwrap(),
        websocket_event["error"]["message"].as_str().unwrap(),
    ] {
        assert!(message.contains("当前模型不支持图片输入"), "{message}");
        assert!(message.contains("请切换到支持图片的模型"), "{message}");
        assert!(message.contains("会话历史中的图片或截图"), "{message}");
        assert!(
            message.contains("Image inputs are not supported for this model"),
            "{message}"
        );
    }
}

#[test]
fn websocket_failure_event_keeps_provider_codes_and_adds_route_context() {
    let (config, provider_id, _) = router_config("https://relay.example/v1".into());
    let snapshot = RouterSnapshot::from_config(&config);
    let route = snapshot.routes.get(&provider_id).unwrap();
    let mut event = json!({
        "type":"response.failed",
        "response":{
            "error":{
                "message":"openai_error",
                "type":"bad_response_status_code",
                "code":"bad_response_status_code"
            }
        }
    });

    let error_summary = annotate_upstream_websocket_failure(
        &mut event,
        route,
        "provider-model",
        "wss://relay.example/v1/responses",
    );

    let error = &event["response"]["error"];
    assert_eq!(error["type"], "bad_response_status_code");
    assert_eq!(error["code"], "bad_response_status_code");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("线路「Relay」"));
    assert!(message.contains("provider-model"));
    assert!(message.contains("openai_error"));
    assert!(message.contains("bad_response_status_code"));
    assert_eq!(
        error_summary.as_deref(),
        Some("type=bad_response_status_code; code=bad_response_status_code")
    );
}

#[tokio::test]
async fn native_responses_alias_reserved_collaboration_tools_for_plaintext_delivery() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let events = [
            json!({"type":"response.output_item.done","output_index":0,"item":{
                "type":"function_call","id":"fc_1","namespace":"agents","name":"followup_task",
                "call_id":"call-1","arguments":"{\"target\":\"/root/a\",\"message\":\"run tests\"}"}}),
            json!({"type":"response.completed","response":{"id":"resp_1","status":"completed",
                "output":[{"type":"function_call","id":"fc_1","namespace":"agents",
                "name":"followup_task","call_id":"call-1",
                "arguments":"{\"target\":\"/root/a\",\"message\":\"run tests\"}"}]}}),
        ];
        let body: String = events
            .iter()
            .map(|event| format!("data: {event}\n\n"))
            .collect();
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        serde_json::from_slice::<Value>(&request.body).unwrap()
    });
    let (config, provider_id, model) =
        router_config(format!("http://{upstream_address}/v1/responses"));
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model": model_alias(&provider_id, &model),
            "stream": true,
            "input": [
                {"role":"user","content":"delegate"},
                {"type":"function_call","namespace":"collaboration","name":"followup_task",
                 "call_id":"call-0","arguments":"{\"target\":\"/root/a\",\"message\":\"earlier\"}",
                 "encrypted_function_args":[]},
                {"type":"function_call_output","call_id":"call-0","output":"queued"}
            ],
            "tools": [{
                "type":"namespace","name":"collaboration","tools":[{
                    "type":"function","name":"followup_task","parameters":{
                        "type":"object",
                        "properties":{
                            "target":{"type":"string"},
                            "message":{"type":"string","encrypted":true}
                        }
                    }
                }]
            }]
        }))
        .send()
        .await
        .unwrap();
    let body = response.text().await.unwrap();
    let sent = upstream_task.await.unwrap();
    router.stop().await.unwrap();

    assert_eq!(sent["tools"][0]["name"], "agents");
    assert!(
        sent["tools"][0]["tools"][0]["parameters"]["properties"]["message"]
            .get("encrypted")
            .is_none()
    );
    assert_eq!(sent["input"][1]["namespace"], "agents");

    let events = parse_responses_websocket_sse_events(&body).unwrap();
    let item = &events[0]["item"];
    assert_eq!(item["namespace"], "collaboration");
    assert_eq!(item["encrypted_function_args"], json!([]));
    let output = &events[1]["response"]["output"][0];
    assert_eq!(output["namespace"], "collaboration");
    assert_eq!(output["encrypted_function_args"], json!([]));
}

#[tokio::test]
async fn native_responses_stream_error_preserves_status_and_safe_details() {
    let logs = tempfile::tempdir().unwrap();
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let original = format!(
        "  {{\n  \"error\":{{\"message\":\"image exceeds the provider limit for sk-upstream\",\"type\":\"invalid_request_error\",\"code\":\"image_too_large\"}},\n  \"detail\":\"{}\"\n}}\n",
        "供应商诊断 ".repeat(100)
    );
    let expected = original.replace("sk-upstream", "***");
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = original;
        stream
            .write_all(
                format!(
                    "HTTP/1.1 429 Too Many Requests\r\ncontent-type: application/json\r\nx-request-id: upstream-request-123\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        request.path
    });
    let (mut config, provider_id, model) =
        router_config(format!("http://{upstream_address}/v1/responses"));
    config.route_request_log.enabled = true;
    config.route_request_log.backend = crate::config::RouteRequestLogBackend::Sqlite;
    let router = LocalRouter::start_with_logger(
        &config,
        Arc::new(RouteRequestLogController::with_root(
            logs.path().to_path_buf(),
        )),
    )
    .await
    .unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model": model_alias(&provider_id, &model),
            "input":"inspect the image",
            "stream":true
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert!(
        response
            .headers()
            .get(CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let body = response.text().await.unwrap();
    assert!(body.contains("线路「Relay」"));
    assert!(body.contains("provider-model"));
    assert!(body.contains("HTTP 429"));
    assert!(body.contains("image exceeds the provider limit for ***"));
    assert!(body.contains("image_too_large"));
    assert!(body.contains("上游请求 ID：upstream-request-123"));
    assert!(!body.contains("sk-upstream"));
    let events = parse_responses_websocket_sse_events(&body).unwrap();
    assert_eq!(
        events[0]["response"]["error"]["code"],
        "rate_limit_exceeded"
    );
    assert_eq!(events[0]["response"]["error"]["codey"]["httpStatus"], 429);
    assert_eq!(upstream_task.await.unwrap(), "/v1/responses");
    router.stop().await.unwrap();
    let page = crate::route_request_log::query_route_request_logs(
        logs.path(),
        crate::config::RouteRequestLogBackend::Sqlite,
        crate::route_request_log::RouteRequestLogQuery::default(),
    )
    .unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(
        page.items[0].upstream_error_summary.as_deref(),
        Some(expected.as_str())
    );
    assert_eq!(page.items[0].status_code, Some(429));
    assert_eq!(page.items[0].upstream_status_code, Some(429));
    assert_eq!(page.items[0].status, "failed");
}

#[tokio::test]
async fn responses_compact_restores_route_identity_and_proxies_the_window_unchanged() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let compacted_window = br#"{ "id":"cmp_response", "object":"response.compaction", "output":[{"type":"compaction","encrypted_content":"opaque-window"}] }"#.to_vec();
    let expected_window = compacted_window.clone();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let authorization = incoming_header(&request, "authorization").map(str::to_string);
        let account_id = incoming_header(&request, CHATGPT_ACCOUNT_ID_HEADER).map(str::to_string);
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    compacted_window.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        stream.write_all(&compacted_window).await.unwrap();
        (request.path, authorization, account_id, body)
    });
    let (mut config, provider_id, model) =
        router_config(format!("http://{upstream_address}/v1/responses"));
    config.profiles[0].supports_remote_compaction = true;
    let mut newly_selected = config.profiles[0].clone();
    newly_selected.id = "route-b".into();
    newly_selected.api_key = "sk-new-route".into();
    config.profiles.push(newly_selected);
    config
        .selected_models_by_provider
        .insert("route-b".into(), vec![model.clone()]);
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    assert!(endpoint.supports_remote_compaction);

    let response = test_http_client()
        .post(format!("{}/responses/compact", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .header(CHATGPT_ACCOUNT_ID_HEADER, "acct-must-not-leak")
        // Codex 的压缩仍指定旧模型；新一轮的线路提示不能改换压缩归属。
        .header(
            TURN_METADATA_HEADER,
            json!({ROUTE_METADATA_KEY:"route-b"}).to_string(),
        )
        .json(&json!({
            "model": model_alias(&provider_id, &model),
            "input": [{"role":"user","content":"full context"}],
            "client_metadata": {
                ROUTE_METADATA_KEY: provider_id,
                "keep": "metadata"
            }
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        serde_json::from_slice::<Value>(&expected_window).unwrap()
    );
    let (path, authorization, account_id, body) = upstream_task.await.unwrap();
    assert_eq!(path, "/v1/responses/compact");
    assert_eq!(authorization.as_deref(), Some("Bearer sk-upstream"));
    assert!(account_id.is_none());
    assert_eq!(body["model"], model);
    assert_eq!(body["client_metadata"]["keep"], "metadata");
    assert!(body["client_metadata"].get(ROUTE_METADATA_KEY).is_none());
    router.stop().await.unwrap();
}

#[tokio::test]
async fn responses_v2_compaction_trigger_passes_through_the_native_route() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let sse = concat!(
        "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"compaction\",\"id\":\"cmp_1\",\"encrypted_content\":\"\"}}\n\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"compaction\",\"id\":\"cmp_1\",\"encrypted_content\":\"opaque-window\"}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_compact\",\"object\":\"response\",\"output\":[]}}\n\n"
    );

    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                    sse.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        (request.path, body)
    });
    let (mut config, provider_id, model) =
        router_config(format!("http://{upstream_address}/v1/responses"));
    config.profiles[0].supports_remote_compaction = true;
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model": model_alias(&provider_id, &model),
            "input": [
                {"role":"user","content":"full context"},
                {"type":"compaction_trigger"}
            ],
            "stream": true
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let events = response.text().await.unwrap();
    assert!(events.contains("response.completed"));
    assert!(events.contains("opaque-window"));
    assert!(!events.contains("response.failed"));
    let (path, body) = upstream_task.await.unwrap();
    assert_eq!(path, "/v1/responses");
    assert_eq!(body["model"], model);
    assert_eq!(body["input"][1]["type"], "compaction_trigger");
    router.stop().await.unwrap();
}

#[tokio::test]
async fn adapted_agent_payloads_are_rejected_before_sending() {
    use base64::Engine as _;

    let mut token_bytes = vec![0x80];
    token_bytes.extend_from_slice(&[0x33; 8 + 16 + 16 + 32]);
    let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(token_bytes);
    for protocol in [
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS,
        crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES,
    ] {
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let (mut config, provider_id, model) =
            router_config(format!("http://{}/v1", upstream.local_addr().unwrap()));
        config.profiles[0].upstream_protocol = protocol.into();
        config.profiles[0].normalize();
        let router = LocalRouter::start(&config).await.unwrap();
        let endpoint = router.endpoint();
        let response = test_http_client()
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .json(&json!({
                "model":model_alias(&provider_id, &model),
                "input":[{"type":"agent_message","content":[
                    {"type":"input_text","text":"Message Type: NEW_TASK\nPayload:\n"},
                    {"type":"encrypted_content","encrypted_content":token}
                ]}]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 400);
        let error = response.json::<Value>().await.unwrap();
        assert_eq!(error["error"]["code"], "context_not_portable");
        assert!(!error.to_string().contains(&token));
        assert!(
            tokio::time::timeout(Duration::from_millis(20), upstream.accept())
                .await
                .is_err()
        );
        router.stop().await.unwrap();
    }
}

#[tokio::test]
async fn responses_rejects_opaque_compaction_on_adapted_routes_before_sending() {
    for protocol in [
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS,
        crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES,
    ] {
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let (mut config, provider_id, model) =
            router_config(format!("http://{}/v1", upstream.local_addr().unwrap()));
        config.profiles[0].upstream_protocol = protocol.into();
        config.profiles[0].normalize();
        let router = LocalRouter::start(&config).await.unwrap();
        let endpoint = router.endpoint();
        for (path, input, code) in [(
            "responses",
            json!([{"role":"user","content":"continue"},{"type":"compaction","encrypted_content":"opaque"}]),
            "context_not_portable",
        )] {
            let response = test_http_client()
                .post(format!("{}/{path}", endpoint.base_url))
                .bearer_auth(&endpoint.token)
                .json(&json!({"model":model_alias(&provider_id, &model),"input":input}))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status().as_u16(), 400);
            assert_eq!(
                response.json::<Value>().await.unwrap()["error"]["code"],
                code
            );
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(20), upstream.accept())
                .await
                .is_err()
        );
        router.stop().await.unwrap();
    }
}

#[tokio::test]
async fn context_limit_http_errors_are_structured_on_every_protocol() {
    for protocol in [
        crate::config::UPSTREAM_PROTOCOL_OPENAI_RESPONSES,
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS,
        crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES,
    ] {
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let (mut config, provider_id, model) =
            router_config(format!("http://{}/v1", upstream.local_addr().unwrap()));
        config.profiles[0].upstream_protocol = protocol.into();
        config.profiles[0].normalize();
        let upstream_task = tokio::spawn(async move {
            let (mut socket, _) = upstream.accept().await.unwrap();
            read_http_request(&mut socket).await.unwrap();
            write_json_response(
                &mut socket,
                400,
                &json!({"error":{"code":"context_length_exceeded","message":"context full"}}),
            )
            .await
            .unwrap();
        });
        let router = LocalRouter::start(&config).await.unwrap();
        let endpoint = router.endpoint();
        let response = test_http_client()
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .json(&json!({"model":model_alias(&provider_id, &model),"input":"hello"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 400);
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"]["code"],
            CONTEXT_LENGTH_EXCEEDED
        );
        upstream_task.await.unwrap();
        router.stop().await.unwrap();
    }
}

#[tokio::test]
async fn compaction_timeout_releases_session_and_model_switch_keeps_request_snapshot() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (mut config, provider_id, model) = router_config(format!(
        "http://{}/v1/responses",
        upstream.local_addr().unwrap()
    ));
    config.profiles[0].supports_remote_compaction = true;
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let (received, request_received) = oneshot::channel();
    let upstream_task = tokio::spawn(async move {
        let (mut socket, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut socket).await.unwrap();
        received.send(request).unwrap();
        std::future::pending::<()>().await;
    });
    let url = format!("{}/responses/compact", endpoint.base_url);
    let token = endpoint.token.clone();
    let request_body = json!({"model":model_alias(&provider_id, &model),"input":"full context"});
    let request = test_http_client()
        .post(&url)
        .bearer_auth(&token)
        .header("thread-id", "compaction-test")
        .json(&request_body);
    let pending = tokio::spawn(async move { request.send().await.unwrap() });
    let sent = request_received.await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&sent.body).unwrap()["model"],
        model
    );
    // A concurrent request never reaches either upstream, including while the
    // configured route changes. The first request keeps its captured route.
    config.profiles[0].base_url = "http://127.0.0.1:9/v1/responses".into();
    router.update_config(&config);
    let duplicate = test_http_client()
        .post(&url)
        .bearer_auth(&token)
        .header("thread-id", "compaction-test")
        .json(&request_body)
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate.status().as_u16(), 409);
    assert_eq!(
        duplicate.json::<Value>().await.unwrap()["error"]["code"],
        "compaction_in_progress"
    );
    tokio::time::pause();
    // 非流式压缩的响应头可能要等生成结束才返回,等待期限与普通非流式请求一致。
    tokio::time::advance(UPSTREAM_NON_STREAM_RESPONSE_HEADER_TIMEOUT + Duration::from_secs(1))
        .await;
    tokio::time::resume();
    let timeout = tokio::time::timeout(Duration::from_secs(2), pending)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(timeout.status().as_u16(), 504);
    assert_eq!(
        timeout.json::<Value>().await.unwrap()["error"]["code"],
        "compaction_timeout"
    );
    let retry = test_http_client()
        .post(&url)
        .bearer_auth(&token)
        .header("thread-id", "compaction-test")
        .json(&request_body)
        .send()
        .await
        .unwrap();
    assert_ne!(retry.status().as_u16(), 409);
    upstream_task.abort();
    router.stop().await.unwrap();
}

#[tokio::test]
async fn model_switch_sized_upload_does_not_spend_the_header_timeout() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (config, provider_id, model) =
        router_config(format!("http://{}/v1", upstream.local_addr().unwrap()));
    let (headers_read, headers_read_rx) = oneshot::channel();
    let (release, release_rx) = oneshot::channel::<()>();
    let upstream_task = tokio::spawn(async move {
        let (socket, _) = upstream.accept().await.unwrap();
        let std_socket = socket.into_std().unwrap();
        std_socket.set_nonblocking(false).unwrap();
        let socket = socket2::Socket::from(std_socket);
        // 不读正文时，收紧的接收窗口会把上传堵在半路，旧的 60 秒期限会把这次上传
        // 记成 504。窗口要保持在回环 MSS 的数倍以上（回环 MTU 在部分系统上有
        // 64 KiB），并且全程不再改动：窗口一旦小于一个报文段，发送端会退进零窗口
        // 探测，之后再调大缓冲也补不回这段正文的传输速度。
        socket.set_recv_buffer_size(256 * 1024).unwrap();
        let std_socket: std::net::TcpStream = socket.into();
        std_socket.set_nonblocking(true).unwrap();
        let mut socket = TcpStream::from_std(std_socket).unwrap();
        let mut header = Vec::new();
        let mut byte = [0_u8; 1];
        loop {
            socket.read_exact(&mut byte).await.unwrap();
            header.push(byte[0]);
            if header.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        let header = String::from_utf8(header).unwrap();
        let length = header
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap();
        headers_read.send(length).unwrap();
        release_rx.await.unwrap();
        let mut body = vec![0_u8; length];
        socket
            .read_exact(&mut body)
            .await
            .expect("上传仍应在进行，不能被响应头期限提前掐断");
        let sse = concat!(
            "data: {\"type\":\"response.completed\",\"response\":{",
            "\"id\":\"resp-after-upload\",\"object\":\"response\",\"status\":\"completed\",\"output\":[]}}\n\n"
        );
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                    sse.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    // 1 MiB 正文可能全部进入 Linux/Windows 的发送缓冲；仅缩小接收缓冲不足以
    // 阻塞发送。使用更大的正文，让连接在上游恢复读取前仍有数据等待写出。
    let padding = "x".repeat(16 * 1024 * 1024);
    let mut pending = tokio::spawn(async move {
        test_http_client()
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(endpoint.token)
            .json(&json!({
                "model": model_alias(&provider_id, &model),
                "stream": true,
                "input": padding,
            }))
            .send()
            .await
            .unwrap()
    });
    let length = headers_read_rx.await.unwrap();
    assert!(
        length > 512 * 1024,
        "forwarded body was only {length} bytes"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut pending)
            .await
            .is_err(),
        "upload must still be in progress before the virtual header timeout"
    );
    tokio::time::pause();
    tokio::time::advance(UPSTREAM_RESPONSE_HEADER_TIMEOUT + Duration::from_secs(10)).await;
    tokio::time::resume();
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    let early = tokio::time::timeout(Duration::from_millis(200), &mut pending).await;
    assert!(
        early.is_err(),
        "header timeout included the blocked history upload"
    );
    release.send(()).unwrap();
    // 断言关心的是上传最终走完而不是被记成 504，等待要宽到不会把慢机器误报成
    // 失败，同时短到能及时暴露真正卡死的上传。
    tokio::time::timeout(Duration::from_secs(30), upstream_task)
        .await
        .expect("上游应当读完整段正文并回包")
        .unwrap();
    let response = tokio::time::timeout(Duration::from_secs(30), pending)
        .await
        .expect("upstream response should arrive after the body upload")
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    router.stop().await.unwrap();
}

#[tokio::test]
async fn streaming_header_timeout_still_bounds_the_wait_after_upload() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (config, provider_id, model) =
        router_config(format!("http://{}/v1", upstream.local_addr().unwrap()));
    let (received, received_rx) = oneshot::channel();
    let upstream_task = tokio::spawn(async move {
        let (mut socket, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut socket).await.unwrap();
        received.send(()).unwrap();
        assert!(request.body.len() < 64 * 1024);
        std::future::pending::<()>().await;
    });
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let pending = tokio::spawn(async move {
        test_http_client()
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(endpoint.token)
            .json(&json!({
                "model": model_alias(&provider_id, &model),
                "stream": true,
                "input": "short",
            }))
            .send()
            .await
            .unwrap()
    });
    received_rx.await.unwrap();
    tokio::time::pause();
    tokio::time::advance(UPSTREAM_RESPONSE_HEADER_TIMEOUT + Duration::from_secs(1)).await;
    tokio::time::resume();
    let response = tokio::time::timeout(Duration::from_secs(2), pending)
        .await
        .expect("uploaded requests must still hit the header timeout")
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let body = response.text().await.unwrap();
    assert!(body.contains("upstream_header_timeout"), "{body}");
    let events = parse_responses_websocket_sse_events(&body).unwrap();
    assert_eq!(events[0]["response"]["error"]["codey"]["httpStatus"], 504);
    upstream_task.abort();
    router.stop().await.unwrap();
}

#[tokio::test]
async fn replayed_history_still_waiting_after_the_nominal_header_timeout() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (config, provider_id, model) =
        router_config(format!("http://{}/v1", upstream.local_addr().unwrap()));
    let (received, received_rx) = oneshot::channel();
    let (release, release_rx) = oneshot::channel::<()>();
    let upstream_task = tokio::spawn(async move {
        let (mut socket, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut socket).await.unwrap();
        let length = request.body.len();
        received.send(length).unwrap();
        release_rx.await.unwrap();
        let sse = concat!(
            "data: {\"type\":\"response.completed\",\"response\":{",
            "\"id\":\"resp-after-replay\",\"object\":\"response\",\"status\":\"completed\",\"output\":[]}}\n\n"
        );
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                    sse.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    // 模拟切模型后重放的历史：正文已经进了上游读缓冲，但网关还没给出首字。
    let padding = "x".repeat(4 * 1024 * 1024);
    let mut pending = tokio::spawn(async move {
        test_http_client()
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(endpoint.token)
            .json(&json!({
                "model": model_alias(&provider_id, &model),
                "stream": true,
                "input": padding,
            }))
            .send()
            .await
            .unwrap()
    });
    let length = received_rx.await.unwrap();
    let budget =
        super::lifecycle::response_header_timeout(length, UPSTREAM_RESPONSE_HEADER_TIMEOUT);
    assert!(
        budget > UPSTREAM_RESPONSE_HEADER_TIMEOUT + Duration::from_secs(30),
        "replayed body of {length} bytes did not extend the header budget"
    );
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    tokio::time::pause();
    tokio::time::advance(UPSTREAM_RESPONSE_HEADER_TIMEOUT + Duration::from_secs(10)).await;
    tokio::time::resume();
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut pending)
            .await
            .is_err(),
        "nominal header timeout fired while the replayed upload was still buffered"
    );
    release.send(()).unwrap();
    upstream_task.await.unwrap();
    let response = tokio::time::timeout(Duration::from_secs(30), pending)
        .await
        .expect("upstream response should arrive inside the extended header budget")
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    router.stop().await.unwrap();
}

#[tokio::test]
async fn upstream_error_body_read_stops_at_the_total_deadline() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let mock = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        read_http_request(&mut socket).await.unwrap();
        socket
            .write_all(
                b"HTTP/1.1 500 Internal Server Error\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\n\r\n",
            )
            .await
            .unwrap();
        // 每 50 毫秒写 4 字节:任何一次读取都远在 90 秒空闲期限之内,只有总期限
        // 能结束这次读取。连接被关闭后写入失败,循环随之退出。
        loop {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if socket.write_all(b"4\r\n{\"a\"\r\n").await.is_err() {
                break;
            }
        }
    });
    let response = test_http_client_builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{address}/responses"))
        .send()
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(300);
    let error = tokio::time::timeout(
        Duration::from_secs(5),
        read_bounded_upstream_error_body(response, None, deadline),
    )
    .await
    .expect("非 2xx 响应正文读取必须有总期限")
    .unwrap_err();
    assert!(error.is::<UpstreamResponseDeadline>(), "{error:#}");
    mock.abort();
    let _ = mock.await;
}

const ERROR_BODY_TEST_DEADLINE: Duration = Duration::from_millis(500);

#[tokio::test(flavor = "current_thread")]
async fn non_2xx_error_body_deadline_returns_a_structured_timeout() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (config, provider_id, model) = router_config(format!(
        "http://{}/v1/responses",
        upstream.local_addr().unwrap()
    ));
    let (stop_drip, drip_stopped) = oneshot::channel::<()>();
    let upstream_task = tokio::spawn(async move {
        let (mut socket, _) = upstream.accept().await.unwrap();
        read_http_request(&mut socket).await.unwrap();
        socket
            .write_all(
                b"HTTP/1.1 500 Internal Server Error\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\n\r\n",
            )
            .await
            .unwrap();
        tokio::select! {
            _ = drip_stopped => {}
            _ = async {
                loop {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    if socket.write_all(b"4\r\n{\"a\"\r\n").await.is_err() {
                        break;
                    }
                }
            } => {}
        }
    });
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let request = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({"model":model_alias(&provider_id, &model),"input":"hello"}));
    TEST_UPSTREAM_RESPONSE_BODY_TIMEOUT.set(ERROR_BODY_TEST_DEADLINE);
    let response = tokio::time::timeout(Duration::from_secs(10), request.send())
        .await
        .expect("非 2xx 错误正文读取必须由总期限结束")
        .unwrap();
    let _ = stop_drip.send(());
    assert_eq!(response.status().as_u16(), 504);
    let value = response.json::<Value>().await.unwrap();
    assert_eq!(value["error"]["code"], "upstream_timeout");
    let message = value["error"]["message"].as_str().unwrap();
    assert!(message.contains("上游响应超过总时限"), "{message}");
    upstream_task.await.unwrap();
    router.stop().await.unwrap();
}

#[tokio::test]
async fn compaction_upstream_http_error_releases_the_session_lock() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (mut config, provider_id, model) = router_config(format!(
        "http://{}/v1/responses",
        upstream.local_addr().unwrap()
    ));
    config.profiles[0].supports_remote_compaction = true;
    let upstream_task = tokio::spawn(async move {
        let (mut socket, _) = upstream.accept().await.unwrap();
        read_http_request(&mut socket).await.unwrap();
        write_json_response(
            &mut socket,
            500,
            &json!({"error":{"message":"upstream failed"}}),
        )
        .await
        .unwrap();
        let (mut retry, _) = upstream.accept().await.unwrap();
        read_http_request(&mut retry).await.unwrap();
        write_json_response(
            &mut retry,
            200,
            &json!({"status":"completed","output":[{"type":"compaction","encrypted_content":"opaque"}]}),
        )
        .await
        .unwrap();
    });
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let url = format!("{}/responses/compact", endpoint.base_url);
    let request_body = json!({"model":model_alias(&provider_id, &model),"input":"full context"});
    let first = test_http_client()
        .post(&url)
        .bearer_auth(&endpoint.token)
        .header("thread-id", "compaction-error-body")
        .json(&request_body)
        .send()
        .await
        .unwrap();
    // 上游状态原样回传;错误正文读取结束后同会话的压缩必须可以立即重试。
    assert_eq!(first.status().as_u16(), 500);
    let detail = first.text().await.unwrap();
    assert!(detail.contains("HTTP 500"), "{detail}");
    let retry = test_http_client()
        .post(&url)
        .bearer_auth(&endpoint.token)
        .header("thread-id", "compaction-error-body")
        .json(&request_body)
        .send()
        .await
        .unwrap();
    assert_eq!(retry.status().as_u16(), 200);
    assert!(retry.text().await.unwrap().contains("opaque"));
    upstream_task.await.unwrap();
    router.stop().await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn compaction_error_body_drip_ends_at_the_total_deadline_and_releases_the_session() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (mut config, provider_id, model) = router_config(format!(
        "http://{}/v1/responses",
        upstream.local_addr().unwrap()
    ));
    config.profiles[0].supports_remote_compaction = true;
    let (stop_drip, drip_stopped) = oneshot::channel::<()>();
    let upstream_task = tokio::spawn(async move {
        let (mut socket, _) = upstream.accept().await.unwrap();
        read_http_request(&mut socket).await.unwrap();
        socket
            .write_all(
                b"HTTP/1.1 500 Internal Server Error\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\n\r\n",
            )
            .await
            .unwrap();
        tokio::select! {
            _ = drip_stopped => {}
            _ = async {
                loop {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    if socket.write_all(b"4\r\n{\"a\"\r\n").await.is_err() {
                        break;
                    }
                }
            } => {}
        }
        drop(socket);
        let (mut retry, _) = upstream.accept().await.unwrap();
        read_http_request(&mut retry).await.unwrap();
        write_json_response(
            &mut retry,
            200,
            &json!({"status":"completed","output":[{"type":"compaction","encrypted_content":"opaque"}]}),
        )
        .await
        .unwrap();
    });
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let url = format!("{}/responses/compact", endpoint.base_url);
    let request_body = json!({"model":model_alias(&provider_id, &model),"input":"full context"});
    let request = test_http_client()
        .post(&url)
        .bearer_auth(&endpoint.token)
        .header("thread-id", "compaction-error-drip")
        .json(&request_body);
    let original_timeout = TEST_UPSTREAM_RESPONSE_BODY_TIMEOUT.replace(ERROR_BODY_TEST_DEADLINE);
    let started = std::time::Instant::now();
    let response = tokio::time::timeout(Duration::from_secs(10), request.send())
        .await
        .expect("非 2xx 压缩错误响应正文必须由总期限结束")
        .unwrap();
    let elapsed = started.elapsed();
    TEST_UPSTREAM_RESPONSE_BODY_TIMEOUT.set(original_timeout);
    assert_eq!(response.status().as_u16(), 504);
    let value = response.json::<Value>().await.unwrap();
    assert_eq!(value["error"]["code"], "compaction_timeout");
    let message = value["error"]["message"].as_str().unwrap();
    assert!(message.contains("上游响应超过总时限"), "{message}");
    assert!(
        elapsed >= ERROR_BODY_TEST_DEADLINE,
        "错误正文读取提前结束：{elapsed:?}"
    );
    let _ = stop_drip.send(());
    let retry = test_http_client()
        .post(&url)
        .bearer_auth(&endpoint.token)
        .header("thread-id", "compaction-error-drip")
        .json(&request_body)
        .send()
        .await
        .unwrap();
    assert_eq!(
        retry.status().as_u16(),
        200,
        "总期限结束后压缩会话锁必须释放"
    );
    assert!(retry.text().await.unwrap().contains("opaque"));
    upstream_task.await.unwrap();
    router.stop().await.unwrap();
}

#[tokio::test]
async fn compaction_waits_past_the_removed_request_deadline() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (mut config, provider_id, model) = router_config(format!(
        "http://{}/v1/responses",
        upstream.local_addr().unwrap()
    ));
    config.profiles[0].supports_remote_compaction = true;
    let (received, upstream_received) = oneshot::channel();
    let (release, upstream_release) = oneshot::channel();
    let upstream_task = tokio::spawn(async move {
        let (mut socket, _) = upstream.accept().await.unwrap();
        read_http_request(&mut socket).await.unwrap();
        received.send(()).unwrap();
        upstream_release.await.unwrap();
        write_json_response(
            &mut socket,
            200,
            &json!({"status":"completed","output":[{"type":"compaction","encrypted_content":"opaque"}]}),
        )
        .await
        .unwrap();
    });
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let request = test_http_client()
        .post(format!("{}/responses/compact", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({"model":model_alias(&provider_id, &model),"input":"full context"}));
    let mut pending = tokio::spawn(async move { request.send().await.unwrap() });
    upstream_received.await.unwrap();
    // 旧的压缩请求带 120 秒请求总期限,会在这里被截断;现在等待响应头只用
    // 响应头期限,上游在该期限之后返回即可成功。
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(150)).await;
    tokio::time::resume();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut pending)
            .await
            .is_err()
    );
    release.send(()).unwrap();
    let response = pending.await.unwrap();
    let status = response.status().as_u16();
    let body = response.text().await.unwrap();
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("opaque"), "{body}");
    upstream_task.await.unwrap();
    router.stop().await.unwrap();
}

#[tokio::test]
async fn compaction_upstream_disconnect_reports_the_read_failure() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (mut config, provider_id, model) = router_config(format!(
        "http://{}/v1/responses",
        upstream.local_addr().unwrap()
    ));
    config.profiles[0].supports_remote_compaction = true;
    let upstream_task = tokio::spawn(async move {
        let (mut socket, _) = upstream.accept().await.unwrap();
        read_http_request(&mut socket).await.unwrap();
        // 响应头之后写出不完整的 SSE 帧并断开:读取得到传输层错误,不是超时。
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n5\r\ndata:",
            )
            .await
            .unwrap();
        socket.shutdown().await.unwrap();
    });
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model":model_alias(&provider_id, &model),
            "stream":true,
            "input":[{"type":"compaction_trigger"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 502);
    let value = response.json::<Value>().await.unwrap();
    assert_eq!(value["error"]["code"], "invalid_compaction_response");
    let message = value["error"]["message"].as_str().unwrap();
    assert!(!message.contains("超时"), "{message}");
    assert!(message.contains("读取远程压缩响应失败"), "{message}");
    upstream_task.await.unwrap();
    router.stop().await.unwrap();
}

#[tokio::test]
async fn compaction_stream_can_wait_for_headers_within_its_total_budget() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (mut config, provider_id, model) = router_config(format!(
        "http://{}/v1/responses",
        upstream.local_addr().unwrap()
    ));
    config.profiles[0].supports_remote_compaction = true;
    let (received, wait_received) = oneshot::channel();
    let (release, wait_release) = oneshot::channel();
    let upstream_task = tokio::spawn(async move {
        let (mut socket, _) = upstream.accept().await.unwrap();
        read_http_request(&mut socket).await.unwrap();
        received.send(()).unwrap();
        wait_release.await.unwrap();
        write_json_response(&mut socket, 200, &json!({"status":"completed","output":[{"type":"compaction","encrypted_content":"opaque"}]})).await.unwrap();
    });
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let request = test_http_client().post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({"model":model_alias(&provider_id, &model),"stream":true,"input":[{"type":"compaction_trigger"}]}));
    let mut pending = tokio::spawn(async move { request.send().await.unwrap() });
    wait_received.await.unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut pending)
            .await
            .is_err()
    );
    release.send(()).unwrap();
    let response = pending.await.unwrap();
    assert_eq!(response.status().as_u16(), 200);
    assert!(response.text().await.unwrap().contains("opaque"));
    upstream_task.await.unwrap();
    router.stop().await.unwrap();
}

#[tokio::test]
async fn compaction_large_sse_and_context_errors_keep_their_meaning() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (mut config, provider_id, model) = router_config(format!(
        "http://{}/v1/responses",
        upstream.local_addr().unwrap()
    ));
    config.profiles[0].supports_remote_compaction = true;
    let encrypted = "x".repeat(MAX_UPSTREAM_SSE_BUFFER_BYTES + 1);
    let large = format!(
        "data: {}\n\ndata: {}\n\n",
        json!({"type":"response.output_item.done","output_index":0,"item":{"type":"compaction","encrypted_content":encrypted}}),
        json!({"type":"response.completed","response":{"status":"completed","output":[]}})
    );
    let error = json!({"error":{"code":"context_length_exceeded","message":"context full"}});
    let sse_error = format!(
        "data: {}\n\n",
        json!({"type":"response.failed","response":error})
    );
    let upstream_task = tokio::spawn(async move {
        for (content_type, body) in [
            ("text/event-stream", large),
            ("application/json", error.to_string()),
            ("text/event-stream", sse_error),
        ] {
            let (mut socket, _) = upstream.accept().await.unwrap();
            read_http_request(&mut socket).await.unwrap();
            socket.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        }
    });
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    for expected in [200, 400, 400] {
        let response = test_http_client()
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .json(&json!({"model":model_alias(&provider_id, &model),"input":[{"type":"compaction_trigger"}],"stream":true}))
            .send().await.unwrap();
        assert_eq!(response.status().as_u16(), expected);
        if expected == 200 {
            let body = response.text().await.unwrap();
            assert!(body.contains(&encrypted));
            assert!(body.contains("response.completed"));
        } else {
            assert_eq!(
                response.json::<Value>().await.unwrap()["error"]["code"],
                CONTEXT_LENGTH_EXCEEDED
            );
        }
    }
    upstream_task.await.unwrap();
    router.stop().await.unwrap();
}

#[tokio::test]
async fn invalid_compaction_result_does_not_prevent_a_later_valid_request() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (mut config, provider_id, model) = router_config(format!(
        "http://{}/v1/responses",
        upstream.local_addr().unwrap()
    ));
    config.profiles[0].supports_remote_compaction = true;
    let upstream_task = tokio::spawn(async move {
        for value in [
            json!({"output":[{"type":"message","content":"not a compaction"}]}),
            json!({"status":"failed","output":[{"type":"compaction","encrypted_content":"failed"}]}),
            json!({"status":"incomplete","output":[{"type":"compaction","encrypted_content":"partial"}]}),
            json!({"status":"completed","error":{"code":"server_error"},"output":[{"type":"compaction","encrypted_content":"failed"}]}),
            json!({"output":[{"type":"compaction","encrypted_content":"valid"}]}),
        ] {
            let (mut socket, _) = upstream.accept().await.unwrap();
            read_http_request(&mut socket).await.unwrap();
            write_json_response(&mut socket, 200, &value).await.unwrap();
        }
    });
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let body = json!({"model":model_alias(&provider_id, &model),"input":"full context"});
    for status in [502, 502, 502, 502, 200] {
        let response = test_http_client()
            .post(format!("{}/responses/compact", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .header("thread-id", "same-history")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), status);
        let value = response.json::<Value>().await.unwrap();
        if status == 502 {
            assert_eq!(value["error"]["code"], "invalid_compaction_response");
        } else {
            assert_eq!(value["output"][0]["encrypted_content"], "valid");
        }
    }
    assert_eq!(body["input"], "full context");
    upstream_task.await.unwrap();
    router.stop().await.unwrap();
}

#[tokio::test]
async fn responses_route_normalizes_tool_schemas_and_passes_web_search_natively() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        let response = json!({
            "id":"resp-search",
            "object":"response",
            "output":[{
                "type":"message",
                "role":"assistant",
                "content":[{
                    "type":"output_text",
                    "text":"search result",
                    "annotations":[]
                }]
            }]
        })
        .to_string();
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{response}",
                    response.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        (request.path, body)
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol = crate::config::UPSTREAM_PROTOCOL_OPENAI_RESPONSES.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model":model_alias(&provider_id, &model),
            "input":"search the web",
            "tools":[
                {
                    "type":"web_search",
                    "search_context_size":"high",
                    "filters":{"allowed_domains":["example.com"]},
                    "return_token_budget":2048,
                    "external_web_access":false
                },
                {
                    "type":"function",
                    "name":"automation_update",
                    "parameters":{
                        "anyOf":[
                            {"type":"object","properties":{"mode":{"const":"view"}},"required":["mode"]},
                            {"oneOf":[{}, {"type":"null"}]},
                            {"type":"null"}
                        ]
                    }
                },
                {
                    "type":"function",
                    "name":"read_file",
                    "parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}
                }
            ]
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let (path, body) = upstream_task.await.unwrap();
    assert_eq!(path, "/v1/responses");
    assert_eq!(body["model"], model);
    assert_eq!(body["tools"][0]["type"], "web_search");
    let union = &body["tools"][1]["parameters"];
    assert_eq!(union["type"], "object");
    for keyword in ["anyOf", "oneOf", "allOf"] {
        assert!(union.get(keyword).is_none(), "{keyword}");
    }
    assert_eq!(union["properties"]["mode"]["type"], "string");
    assert!(union.get("required").is_none());
    assert_eq!(
        body["tools"][2]["parameters"],
        json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]})
    );
    assert_eq!(
        body["tools"][0]["filters"]["allowed_domains"][0],
        "example.com"
    );
    assert_eq!(body["tools"][0]["return_token_budget"], 2048);
    assert_eq!(body["tools"][0]["external_web_access"], false);
    router.stop().await.unwrap();
}

#[tokio::test]
async fn chat_completions_route_uses_its_path_key_and_returns_responses_sse() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let authorization = incoming_header(&request, "authorization").map(str::to_string);
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        let sse = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"inspect \"}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"the file\"}},{\"index\":1,\"delta\":{\"reasoning_content\":\"ignored\"}}]}\n\n",
            "data: {\"id\":\"chatcmpl-stream\",\"created\":123,\"model\":\"provider-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello \",\"tool_calls\":null},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-stream\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-stream\",\"type\":\"function\",\"function\":{\"name\":\"lookup\",\"arguments\":\"{\\\"q\\\":\"}}]},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-stream\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"1}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: {\"id\":\"chatcmpl-stream\",\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":3,\"total_tokens\":7}}\n\n",
            "data: [DONE]\n\n"
        );
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                    sse.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        (request.path, authorization, body)
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model": model_alias(&provider_id, &model),
            "input": "hello",
            "stream": true
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert!(
        response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("text/event-stream")
    );
    let events = response.text().await.unwrap();
    assert!(events.contains("response.output_text.delta"));
    assert!(events.contains("response.function_call_arguments.delta"));
    assert!(events.contains("\"call_id\":\"call-stream\""));
    assert!(events.contains("\"input_tokens\":4"));
    assert!(events.contains("response.completed"));

    let parsed = events
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    let output = parsed
        .iter()
        .filter(|event| event["type"] == "response.output_item.done")
        .map(|event| event["item"].clone())
        .collect::<Vec<_>>();
    let completed = parsed
        .iter()
        .find(|event| event["type"] == "response.completed")
        .unwrap();
    assert_eq!(completed["response"]["output"], json!(output));
    assert_eq!(output[0]["content"][0]["text"], "inspect the file");
    assert_eq!(completed["response"]["output_text"], "hello ");
    let mut next_input = output;
    next_input.push(json!({"type":"function_call_output","call_id":"call-stream","output":"done"}));
    let next = responses_to_chat_completions_body(&json!({
        "model":"provider-model", "input":next_input,
    }))
    .unwrap();
    assert_eq!(next["messages"][0]["reasoning_content"], "inspect the file");
    assert_eq!(next["messages"][0]["tool_calls"][0]["id"], "call-stream");
    assert_eq!(next["messages"][1]["tool_call_id"], "call-stream");

    let (path, authorization, body) = upstream_task.await.unwrap();
    assert_eq!(path, "/v1/chat/completions");
    assert_eq!(authorization.as_deref(), Some("Bearer sk-upstream"));
    assert_eq!(body["model"], "provider-model");
    assert_eq!(body["messages"][0]["content"], "hello");
    assert_eq!(body["stream_options"]["include_usage"], true);
    router.stop().await.unwrap();
}

#[tokio::test]
async fn chat_stream_tool_type_tolerates_blank_deltas_and_rejects_unknown_types() {
    for (call_type, accepted) in [
        ("", true),
        (" \t\r\n", true),
        ("function", true),
        ("unknown", false),
        (" function ", false),
    ] {
        let chunks = [
            json!({"choices":[{"index":0,"delta":{"tool_calls":[
                {"index":0,"id":"call-first","type":call_type,"function":{"name":"lookup","arguments":"{\"q\":\""}},
                {"index":1,"id":"call-second","function":{"name":"count","arguments":"{\"n\":"}}
            ]}}]}),
            json!({"choices":[{"index":0,"delta":{"tool_calls":[
                {"index":1,"type":" \t","function":{"arguments":"2"}},
                {"index":0,"type":"","function":{"arguments":"hello"}}
            ]}}]}),
            json!({"choices":[{"index":0,"delta":{"tool_calls":[
                {"index":0,"function":{"arguments":"\"}"}},
                {"index":1,"type":"","function":{"arguments":"}"}}
            ]},"finish_reason":"tool_calls"}]}),
        ];
        let mut sse = chunks
            .iter()
            .map(|chunk| format!("data: {chunk}\n\n"))
            .collect::<String>();
        sse.push_str("data: [DONE]\n\n");

        // 缓冲解析和实时转发对类型的处理必须一致。
        let collected = parse_chat_completion_sse_bytes(sse.as_bytes(), "provider-model");
        if accepted {
            let collected = collected.unwrap();
            let calls = collected["choices"][0]["message"]["tool_calls"]
                .as_array()
                .unwrap();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0]["function"]["arguments"], r#"{"q":"hello"}"#);
            assert_eq!(calls[1]["function"]["arguments"], r#"{"n":2}"#);
        } else {
            assert!(collected.unwrap_err().to_string().contains("不受支持"));
        }

        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let upstream_address = upstream.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            let (mut stream, _) = upstream.accept().await.unwrap();
            read_http_request(&mut stream).await.unwrap();
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                        sse.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });
        let (mut config, provider_id, model) =
            router_config(format!("http://{upstream_address}/v1"));
        config.profiles[0].upstream_protocol =
            crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
        config.profiles[0].normalize();
        let router = LocalRouter::start(&config).await.unwrap();
        let endpoint = router.endpoint();
        let response = test_http_client()
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .json(&json!({
                "model":model_alias(&provider_id, &model),
                "input":"hello", "stream":true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let body = response.text().await.unwrap();
        let events = body
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        if accepted {
            assert!(!body.contains("response.failed"));
            let completed = events
                .iter()
                .find(|event| event["type"] == "response.completed")
                .unwrap();
            let calls = completed["response"]["output"].as_array().unwrap();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0]["call_id"], "call-first");
            assert_eq!(calls[0]["name"], "lookup");
            assert_eq!(calls[0]["arguments"], r#"{"q":"hello"}"#);
            assert_eq!(calls[1]["call_id"], "call-second");
            assert_eq!(calls[1]["name"], "count");
            assert_eq!(calls[1]["arguments"], r#"{"n":2}"#);
        } else {
            assert!(!body.contains("response.completed"));
            let failed = events
                .iter()
                .find(|event| event["type"] == "response.failed")
                .unwrap();
            assert_eq!(failed["response"]["error"]["code"], "upstream_stream_error");
        }
        upstream_task.await.unwrap();
        router.stop().await.unwrap();
    }
}

#[tokio::test]
async fn adapted_stream_failures_keep_redacted_diagnostics_in_request_logs() {
    for case in [
        "provider_error",
        "buffered_chat_error",
        "buffered_anthropic_error",
        "anthropic_json",
        "invalid_tool_type",
        "custom_unknown_reason",
        "custom_tool_calls",
        "custom_length",
    ] {
        let streaming = !case.starts_with("buffered_");
        let logs = tempfile::tempdir().unwrap();
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let upstream_address = upstream.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            let (mut stream, _) = upstream.accept().await.unwrap();
            let request = read_http_request(&mut stream).await.unwrap();
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let sse = match case {
                "provider_error" | "buffered_chat_error" | "buffered_anthropic_error" => format!(
                    "data: {}\n\n",
                    json!({"error":{"message":format!("Bearer sk-upstream {}", "错误".repeat(3000)), "code":"bad_request"}, "choices":[{"delta":{"content":"private-content"}}], "input":"private-body"})
                ),
                "anthropic_json" => "data: {invalid JSON}\n\n".to_string(),
                "invalid_tool_type" => format!(
                    "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                    json!({"choices":[{"delta":{"content":"partial"}}]}),
                    json!({"choices":[{"delta":{"tool_calls":[
                        {"index":4,"id":"private-first","function":{"name":"lookup","arguments":"{}"}},
                        {"index":5,"type":"private-value","id":"private-id","function":{"arguments":"private-input"}}
                    ]}}]})
                ),
                _ => {
                    let name = body["tools"][0]["function"]["name"].as_str().unwrap();
                    let finish_reason = match case {
                        "custom_length" => "length",
                        "custom_unknown_reason" => "private-finish-reason",
                        _ => "tool_calls",
                    };
                    format!(
                        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                        json!({"choices":[{"index":0,"delta":{"tool_calls":[{
                            "index":0,"id":"call-patch","type":"function",
                            "function":{"name":name,"arguments":"{\"input\":\"unfinished"}
                        }]}}]}),
                        json!({"choices":[{"index":0,"delta":{"tool_calls":[{
                            "index":0,"type":"","function":{"arguments":" patch"}
                        }]},"finish_reason":finish_reason}]})
                    )
                }
            };
            stream.write_all(format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nx-oneapi-request-id: relay-stream-123\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                sse.len()
            ).as_bytes()).await.unwrap();
        });
        let (mut config, provider_id, model) =
            router_config(format!("http://{upstream_address}/v1"));
        config.profiles[0].upstream_protocol =
            if matches!(case, "anthropic_json" | "buffered_anthropic_error") {
                crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES
            } else {
                crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS
            }
            .into();
        config.profiles[0].normalize();
        config.route_request_log.enabled = true;
        config.route_request_log.backend = RouteRequestLogBackend::Sqlite;
        config.route_request_log.batch_size = 1;
        let router = LocalRouter::start_with_logger(
            &config,
            Arc::new(RouteRequestLogController::with_root(
                logs.path().to_path_buf(),
            )),
        )
        .await
        .unwrap();
        let endpoint = router.endpoint();
        let response = test_http_client()
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .json(&json!({
                "model":model_alias(&provider_id, &model),"input":"hello","stream":streaming,
                "tools":[{"type":"custom","name":"apply_patch"}]
            }))
            .send()
            .await
            .unwrap();
        let status = response.status();
        let body = response.text().await.unwrap();
        let expected_code = if streaming {
            assert_eq!(status, reqwest::StatusCode::OK, "{case}");
            assert!(body.contains("response.failed"), "{case}: {body}");
            "upstream_stream_error"
        } else {
            assert_eq!(status, reqwest::StatusCode::BAD_GATEWAY, "{case}");
            assert!(
                body.contains("bad_request") && body.contains("***"),
                "{case}"
            );
            "upstream_protocol_error"
        };
        assert!(!body.contains("response.completed"), "{case}: {body}");
        assert!(
            !body.contains("response.output_item.done"),
            "{case}: {body}"
        );
        assert!(!body.contains("sk-upstream"));
        upstream_task.await.unwrap();
        router.stop().await.unwrap();

        let page = crate::route_request_log::query_route_request_logs(
            logs.path(),
            RouteRequestLogBackend::Sqlite,
            crate::route_request_log::RouteRequestLogQuery::default(),
        )
        .unwrap();
        assert_eq!(page.total, 1, "{case}");
        let item = &page.items[0];
        assert_eq!(item.error_code.as_deref(), Some(expected_code), "{case}");
        assert_eq!(
            item.upstream_request_id.as_deref(),
            Some("relay-stream-123")
        );
        let summary = item.upstream_error_summary.as_deref().expect(case);
        assert!(!summary.contains("sk-upstream"));
        assert!(
            !summary.contains("private-") && !body.contains("private-"),
            "{case}"
        );
        assert!(summary.chars().count() <= 4097);
        match case {
            "provider_error" | "buffered_chat_error" | "buffered_anthropic_error" => {
                assert!(summary.contains("上游流返回错误"));
                assert!(summary.contains("bad_request"));
                assert!(summary.contains("***"));
                assert!(summary.ends_with('…'));
            }
            "anthropic_json" => {
                assert!(summary.contains("Anthropic Messages SSE data 不是有效 JSON"))
            }
            "invalid_tool_type" => {
                assert!(body.contains("partial"));
                assert!(
                    summary.contains("tool_calls[].type") && summary.contains("index=5"),
                    "{summary}"
                );
                assert!(!body.contains("function_call_arguments.delta"));
            }
            _ => {
                let reason = match case {
                    "custom_length" => "length",
                    "custom_unknown_reason" => "unknown",
                    _ => "tool_calls",
                };
                assert!(
                    summary.contains(&format!("finish_reason={reason}")),
                    "{summary}"
                );
                assert!(summary.contains("Chat custom tool_call.function.arguments 不是有效 JSON"));
                assert!(summary.contains("EOF while parsing a string"));
                assert!(!summary.contains("unfinished patch"));
            }
        }
    }
}

#[tokio::test]
async fn request_log_keeps_the_upstream_model_apart_from_the_codex_selector() {
    let logs = tempfile::tempdir().unwrap();
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        let sse = concat!(
            "data: {\"id\":\"chatcmpl-log\",\"created\":1,\"model\":\"provider-actual\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-log\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":1,\"total_tokens\":3}}\n\n",
            "data: [DONE]\n\n"
        );
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                    sse.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        body
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    config.profiles[0].normalize();
    config.route_request_log.enabled = true;
    config.route_request_log.backend = RouteRequestLogBackend::Sqlite;
    config.route_request_log.batch_size = 1;
    let router = LocalRouter::start_with_logger(
        &config,
        Arc::new(RouteRequestLogController::with_root(
            logs.path().to_path_buf(),
        )),
    )
    .await
    .unwrap();
    let endpoint = router.endpoint();
    // Codex 选择器带线路前缀，发往上游的是线路配置里的模型名。
    let selector = model_alias(&provider_id, &model);

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model": selector.clone(),
            "input": "hello",
            "stream": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let _ = response.text().await.unwrap();
    let body = upstream_task.await.unwrap();
    assert_eq!(body["model"], model);
    router.stop().await.unwrap();

    let page = crate::route_request_log::query_route_request_logs(
        logs.path(),
        RouteRequestLogBackend::Sqlite,
        crate::route_request_log::RouteRequestLogQuery::default(),
    )
    .unwrap();
    assert_eq!(page.total, 1);
    let item = &page.items[0];
    assert_eq!(item.requested_model, selector);
    assert_eq!(item.model.as_deref(), Some(model.as_str()));
    // 桥接线路从上游响应里取回报的实际模型，与发往上游的模型区分开。
    assert_eq!(
        item.upstream_response_model.as_deref(),
        Some("provider-actual")
    );
}

#[tokio::test]
async fn request_log_projects_the_model_a_native_responses_upstream_reports() {
    let logs = tempfile::tempdir().unwrap();
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        let sse = concat!(
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-log\",\"object\":\"response\",\"status\":\"in_progress\",\"model\":\"provider-actual\",\"output\":[]}}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-log\",\"object\":\"response\",\"status\":\"completed\",\"model\":\"provider-actual\",\"output\":[],\"usage\":{\"input_tokens\":2,\"output_tokens\":1,\"total_tokens\":3}}}\n\n"
        );
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                    sse.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        body
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.route_request_log.enabled = true;
    config.route_request_log.backend = RouteRequestLogBackend::Sqlite;
    config.route_request_log.batch_size = 1;
    let router = LocalRouter::start_with_logger(
        &config,
        Arc::new(RouteRequestLogController::with_root(
            logs.path().to_path_buf(),
        )),
    )
    .await
    .unwrap();
    let endpoint = router.endpoint();
    let selector = model_alias(&provider_id, &model);

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model": selector,
            "input": "hello",
            "stream": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let events = response.text().await.unwrap();
    assert!(events.contains("\"model\":\"provider-actual\""));
    let body = upstream_task.await.unwrap();
    assert_eq!(body["model"], model);
    router.stop().await.unwrap();

    let page = crate::route_request_log::query_route_request_logs(
        logs.path(),
        RouteRequestLogBackend::Sqlite,
        crate::route_request_log::RouteRequestLogQuery::default(),
    )
    .unwrap();
    assert_eq!(page.total, 1);
    let item = &page.items[0];
    assert_eq!(item.upstream_transport.as_deref(), Some("http_sse"));
    assert_eq!(item.model.as_deref(), Some(model.as_str()));
    // 原生转发线路由原始响应字节里投影出上游回报的模型。
    assert_eq!(
        item.upstream_response_model.as_deref(),
        Some("provider-actual")
    );
}

#[tokio::test]
async fn chat_route_maps_web_search_for_provider_scoped_model_without_model_name_gate() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        write_json_response(
            &mut stream,
            200,
            &json!({
                "id":"chatcmpl-search",
                "created":123,
                "model":body["model"],
                "choices":[{
                    "message":{"role":"assistant","content":"search result"},
                    "finish_reason":"stop"
                }],
                "usage":{"prompt_tokens":4,"completion_tokens":2,"total_tokens":6}
            }),
        )
        .await
        .unwrap();
        (request.path, body)
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model":model_alias(&provider_id, &model),
            "input":"search the web",
            "tools":[{
                "type":"web_search",
                "search_context_size":"high"
            }],
            "tool_choice":{"type":"web_search"}
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.json::<Value>().await.unwrap()["output_text"],
        "search result"
    );
    let (path, body) = upstream_task.await.unwrap();
    assert_eq!(path, "/v1/chat/completions");
    assert_eq!(body["model"], "provider-model");
    assert_eq!(
        body["web_search_options"],
        json!({"search_context_size":"high"})
    );
    assert!(body.get("tools").is_none());
    router.stop().await.unwrap();
}

#[tokio::test]
async fn chat_route_drops_ambient_auto_web_search_before_contacting_upstream() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        write_json_response(
            &mut stream,
            200,
            &json!({
                "id":"chatcmpl-ambient-search",
                "created":123,
                "model":body["model"],
                "choices":[{
                    "message":{"role":"assistant","content":"normal answer"},
                    "finish_reason":"stop"
                }],
                "usage":{"prompt_tokens":2,"completion_tokens":2,"total_tokens":4}
            }),
        )
        .await
        .unwrap();
        (request.path, body)
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model":model_alias(&provider_id, &model),
            "input":"1",
            "tools":[{"type":"web_search"}],
            "tool_choice":"auto"
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.json::<Value>().await.unwrap()["output_text"],
        "normal answer"
    );
    let (path, body) = upstream_task.await.unwrap();
    assert_eq!(path, "/v1/chat/completions");
    assert_eq!(body["model"], "provider-model");
    assert!(body.get("web_search_options").is_none());
    assert!(body.get("tools").is_none());
    assert!(body.get("tool_choice").is_none());
    router.stop().await.unwrap();
}

#[tokio::test]
async fn responses_route_passes_web_search_through_without_chat_conversion() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        write_json_response(
            &mut stream,
            200,
            &json!({
                "id":"resp-search",
                "object":"response",
                "model":body["model"],
                "output_text":"native search"
            }),
        )
        .await
        .unwrap();
        (request.path, body)
    });
    let (config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model":model_alias(&provider_id, &model),
            "input":"search the web",
            "tools":[{
                "type":"web_search",
                "search_context_size":"high"
            }]
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.json::<Value>().await.unwrap()["output_text"],
        "native search"
    );
    let (path, body) = upstream_task.await.unwrap();
    assert_eq!(path, "/v1/responses");
    assert_eq!(body["model"], "provider-model");
    assert_eq!(body["tools"][0]["type"], "web_search");
    assert!(body.get("web_search_options").is_none());
    router.stop().await.unwrap();
}

#[tokio::test]
async fn native_responses_route_rejects_unrecoverable_synthetic_history_and_preserves_real_ids() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let mut forwarded = Vec::new();
        for _ in 0..1 {
            let (mut stream, _) = upstream.accept().await.unwrap();
            let request = read_http_request(&mut stream).await.unwrap();
            let body = serde_json::from_slice::<Value>(&request.body).unwrap();
            write_json_response(
                &mut stream,
                200,
                &json!({
                    "id":"resp-upstream",
                    "object":"response",
                    "model":body["model"],
                    "output_text":"ok"
                }),
            )
            .await
            .unwrap();
            forwarded.push(body);
        }
        forwarded
    });
    let (config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let client = test_http_client();
    let alias = model_alias(&provider_id, &model);

    for previous_response_id in ["resp_codey_wrapped", "resp_upstream"] {
        let response = client
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .json(&json!({
                "model": alias,
                "input": "continue",
                "previous_response_id": previous_response_id,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status().as_u16(),
            if is_codey_synthetic_response_id(previous_response_id) {
                400
            } else {
                200
            }
        );
    }

    let forwarded = upstream_task.await.unwrap();
    assert_eq!(forwarded.len(), 1);
    assert_eq!(forwarded[0]["model"], "provider-model");
    assert_eq!(forwarded[0]["previous_response_id"], "resp_upstream");
    router.stop().await.unwrap();
}

#[tokio::test]
async fn model_switch_from_chat_to_native_expands_synthetic_history_in_order() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (mut config, provider_id, model) =
        router_config(format!("http://{}/v1", upstream.local_addr().unwrap()));
    let mut native = config.profiles[0].clone();
    native.id = "route-native".into();
    native.source_provider_id = Some("route-native".into());
    native.normalize();
    config
        .selected_models_by_provider
        .insert("route-native".into(), vec![model.clone()]);
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    config.profiles[0].normalize();
    config.profiles.push(native);
    let upstream_task = tokio::spawn(async move {
        let (mut first, _) = upstream.accept().await.unwrap();
        read_http_request(&mut first).await.unwrap();
        let sse = concat!(
            "data: {\"id\":\"chat-first\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"private bridge reasoning\"}}]}\n\n",
            "data: {\"id\":\"chat-first\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"remembered answer\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        first.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}", sse.len()).as_bytes()).await.unwrap();
        let (mut second, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut second).await.unwrap();
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        write_json_response(
            &mut second,
            200,
            &json!({"id":"resp-native","object":"response","status":"completed","output":[]}),
        )
        .await
        .unwrap();
        body
    });
    let router = LocalRouter::start(&config).await.unwrap();
    let mut socket = connect_router_websocket(&router.endpoint()).await;
    let mut previous: Option<String> = None;
    for (provider, input) in [
        (provider_id.as_str(), "original task"),
        ("route-native", "continue"),
    ] {
        socket.send(WebSocketMessage::Text(json!({"type":"response.create","model":model_alias(provider, &model),"input":input,"previous_response_id":previous}).to_string().into())).await.unwrap();
        previous = Some(
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    let message = socket.next().await.unwrap().unwrap();
                    if let WebSocketMessage::Text(text) = message {
                        let event: Value = serde_json::from_str(&text).unwrap();
                        assert_ne!(event["type"], "response.failed", "{event}");
                        if event["type"] == "response.completed" {
                            break event["response"]["id"].as_str().unwrap().to_string();
                        }
                    }
                }
            })
            .await
            .unwrap(),
        );
    }
    let sent = upstream_task.await.unwrap();
    assert!(sent.get("previous_response_id").is_none());
    assert_eq!(sent["input"][0], "original task");
    assert_eq!(sent["input"][1]["type"], "reasoning");
    assert!(sent["input"][1].get("encrypted_content").is_none());
    assert_eq!(sent["input"][1]["content"], json!([]));
    assert_eq!(
        sent["input"][1]["summary"][0]["text"],
        "private bridge reasoning"
    );
    assert_eq!(sent["input"][2]["role"], "assistant");
    assert_eq!(sent["input"][2]["content"][0]["text"], "remembered answer");
    assert_eq!(sent["input"][3], "continue");
    socket.close(None).await.unwrap();
    router.stop().await.unwrap();
}

#[tokio::test]
async fn native_route_switch_drops_previous_provider_reasoning_state() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let (mut config, provider_a, model) = router_config(format!("http://{upstream_address}/v1"));
    let mut route_b = config.profiles[0].clone();
    route_b.id = "route-native-b".into();
    route_b.name = "Native B".into();
    route_b.normalize();
    let provider_b = route_b.provider_id().to_string();
    config.profiles.push(route_b);
    config
        .selected_models_by_provider
        .insert(provider_b.clone(), vec![model.clone()]);
    let upstream_task = tokio::spawn(async move {
        let mut bodies = Vec::new();
        for _ in 0..2 {
            let (mut stream, _) = upstream.accept().await.unwrap();
            let request = read_http_request(&mut stream).await.unwrap();
            let body = serde_json::from_slice::<Value>(&request.body).unwrap();
            write_json_response(
                &mut stream,
                200,
                &json!({"id":"resp-native","object":"response","model":body["model"],"output":[]}),
            )
            .await
            .unwrap();
            bodies.push(body);
        }
        bodies
    });
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let client = test_http_client();

    let first_input = json!([
        {"role":"user","content":"first"},
        {"type":"reasoning","id":"rs_native","summary":[],"content":[{"type":"reasoning_text","text":"Inspect the file before continuing."}]},
        {"type":"function_call","call_id":"call-native","name":"lookup","arguments":"{}"},
        {"type":"function_call_output","call_id":"call-native","output":"done"}
    ]);
    let first = client
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .header("thread-id", "native-provider-switch")
        .json(&json!({"model":model_alias(&provider_a, &model),"input":first_input}))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), reqwest::StatusCode::OK);

    let second = client
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .header("thread-id", "native-provider-switch")
        .json(&json!({
            "model":model_alias(&provider_b, &model),
            "input":[
                {"role":"user","content":"original task"},
                {"type":"reasoning","id":"rs_provider_a","encrypted_content":"opaque-provider-a"},
                {"role":"assistant","content":[{"type":"output_text","text":"visible answer"}]},
                {"role":"user","content":"continue"}
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(second.status(), reqwest::StatusCode::OK);

    let bodies = upstream_task.await.unwrap();
    assert_eq!(bodies[0]["input"], first_input);
    assert_eq!(bodies[1]["input"].as_array().unwrap().len(), 3);
    assert!(
        bodies[1]["input"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| { item.get("type").and_then(Value::as_str) != Some("reasoning") })
    );
    assert_eq!(bodies[1]["input"][1]["role"], "assistant");
    assert_eq!(
        bodies[1]["input"][1]["content"][0]["text"],
        "visible answer"
    );
    router.stop().await.unwrap();
}

#[tokio::test]
async fn native_route_switch_rejects_provider_bound_history_references_locally() {
    for opaque_item in [
        json!({"type":"compaction","id":"cmp_provider_a","encrypted_content":"opaque-provider-a"}),
        json!({"type":"item_reference","id":"item_provider_a"}),
    ] {
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let upstream_address = upstream.local_addr().unwrap();
        let (mut config, provider_a, model) =
            router_config(format!("http://{upstream_address}/v1"));
        let mut route_b = config.profiles[0].clone();
        route_b.id = "route-native-b".into();
        route_b.name = "Native B".into();
        route_b.normalize();
        let provider_b = route_b.provider_id().to_string();
        config.profiles.push(route_b);
        config
            .selected_models_by_provider
            .insert(provider_b.clone(), vec![model.clone()]);
        let upstream_task = tokio::spawn(async move {
            let (mut first, _) = upstream.accept().await.unwrap();
            let request = read_http_request(&mut first).await.unwrap();
            let body = serde_json::from_slice::<Value>(&request.body).unwrap();
            write_json_response(
                &mut first,
                200,
                &json!({"id":"resp-native","object":"response","model":body["model"],"output":[]}),
            )
            .await
            .unwrap();
            if let Ok(Ok((mut second, _))) =
                tokio::time::timeout(Duration::from_millis(250), upstream.accept()).await
            {
                let _request = read_http_request(&mut second).await.unwrap();
                write_json_response(
                    &mut second,
                    200,
                    &json!({"id":"unexpected-forward","object":"response","output":[]}),
                )
                .await
                .unwrap();
                return true;
            }
            false
        });
        let router = LocalRouter::start(&config).await.unwrap();
        let endpoint = router.endpoint();
        let client = test_http_client();

        let first = client
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .header("thread-id", "native-provider-reference-switch")
            .json(&json!({"model":model_alias(&provider_a, &model),"input":"first"}))
            .send()
            .await
            .unwrap();
        assert_eq!(first.status(), reqwest::StatusCode::OK);

        let second = client
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .header("thread-id", "native-provider-reference-switch")
            .json(&json!({
                "model":model_alias(&provider_b, &model),
                "input":[{"role":"user","content":"continue"},opaque_item.clone()]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(second.status().as_u16(), 400);
        assert_eq!(
            second.json::<Value>().await.unwrap()["error"]["code"],
            "context_not_portable"
        );
        let retry = client
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .header("thread-id", "native-provider-reference-switch")
            .json(&json!({
                "model":model_alias(&provider_b, &model),
                "input":[{"role":"user","content":"continue"},opaque_item]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(retry.status().as_u16(), 400);
        assert_eq!(
            retry.json::<Value>().await.unwrap()["error"]["code"],
            "context_not_portable"
        );
        assert!(!upstream_task.await.unwrap());
        router.stop().await.unwrap();
    }
}

#[tokio::test]
async fn non_stream_chat_adapter_requests_upstream_stream_and_returns_json() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let (request_body_sent, request_body_received) = oneshot::channel();
    let (first_event_sent, first_event_observed) = oneshot::channel();
    let (release_upstream, wait_for_release) = oneshot::channel();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        request_body_sent.send(body.clone()).unwrap();
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        write_test_http_chunk(
            &mut stream,
            "data: {\"id\":\"chatcmpl-internal-stream\",\"model\":\"provider-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"first-token\"},\"finish_reason\":null}]}\n\n",
        )
        .await;
        first_event_sent.send(()).unwrap();
        wait_for_release.await.unwrap();
        write_test_http_chunk(
            &mut stream,
            "data: {\"id\":\"chatcmpl-internal-stream\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\" done\"},\"finish_reason\":\"stop\"}]}\n\ndata: {\"id\":\"chatcmpl-internal-stream\",\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":3,\"total_tokens\":7}}\n\ndata: [DONE]\n\n",
        )
        .await;
        stream.write_all(b"0\r\n\r\n").await.unwrap();
        body
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let mut client_task = tokio::spawn(async move {
        test_http_client()
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .json(&json!({
                "model": model_alias(&provider_id, &model),
                "input": "hello"
            }))
            .send()
            .await
            .unwrap()
    });
    let upstream_body = request_body_received.await.unwrap();
    assert_eq!(upstream_body["stream"], true);
    assert_eq!(upstream_body["stream_options"]["include_usage"], true);
    first_event_observed.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut client_task)
            .await
            .is_err(),
        "non-stream downstream response must wait for the complete upstream stream"
    );

    release_upstream.send(()).unwrap();
    let response = tokio::time::timeout(Duration::from_secs(2), client_task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let response = response.json::<Value>().await.unwrap();
    assert_eq!(response["output_text"], "first-token done");
    assert_eq!(response["usage"]["total_tokens"], 7);
    assert_eq!(upstream_task.await.unwrap()["stream"], true);
    router.stop().await.unwrap();
}

#[tokio::test]
async fn chat_adapter_streams_mislabeled_sse_before_upstream_completes() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let (first_event_sent, first_event_observed) = oneshot::channel();
    let (release_upstream, wait_for_release) = oneshot::channel();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let _request = read_http_request(&mut stream).await.unwrap();
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        write_test_http_chunk(
            &mut stream,
            "data: {\"id\":\"chatcmpl-progressive\",\"model\":\"provider-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"first-token\"},\"finish_reason\":null}]}\n\n",
        )
        .await;
        first_event_sent.send(()).unwrap();
        wait_for_release.await.unwrap();
        write_test_http_chunk(
            &mut stream,
            "data: {\"id\":\"chatcmpl-progressive\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
        )
        .await;
        stream.write_all(b"0\r\n\r\n").await.unwrap();
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let mut response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model":model_alias(&provider_id, &model),
            "input":"hello",
            "stream":true,
        }))
        .send()
        .await
        .unwrap();
    first_event_observed.await.unwrap();
    let first_payload = tokio::time::timeout(Duration::from_secs(2), async {
        let mut payload = Vec::new();
        loop {
            let chunk = response.chunk().await.unwrap().unwrap();
            payload.extend_from_slice(&chunk);
            if String::from_utf8_lossy(&payload).contains("first-token") {
                break payload;
            }
        }
    })
    .await
    .unwrap();
    let first_payload = String::from_utf8_lossy(&first_payload);
    assert!(first_payload.contains("response.output_text.delta"));
    assert!(!first_payload.contains("response.completed"));

    release_upstream.send(()).unwrap();
    let mut remaining = Vec::new();
    while let Some(chunk) = response.chunk().await.unwrap() {
        remaining.extend_from_slice(&chunk);
    }
    assert!(String::from_utf8_lossy(&remaining).contains("response.completed"));

    upstream_task.await.unwrap();
    router.stop().await.unwrap();
}

#[tokio::test]
async fn anthropic_route_uses_messages_key_headers_and_returns_responses_sse() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let authorization = incoming_header(&request, "authorization").map(str::to_string);
        let api_key = incoming_header(&request, "x-api-key").map(str::to_string);
        let version = incoming_header(&request, "anthropic-version").map(str::to_string);
        let account_id = incoming_header(&request, "chatgpt-account-id").map(str::to_string);
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        let upstream_tool_name = body["tools"][0]["name"].as_str().unwrap();
        assert!(upstream_tool_name.starts_with(NAMESPACE_UPSTREAM_TOOL_PREFIX));
        let sse = [
            (
                "message_start",
                json!({
                    "type":"message_start",
                    "message":{
                        "id":"msg-stream",
                        "type":"message",
                        "role":"assistant",
                        "model":"claude-sonnet-test",
                        "content":[],
                        "usage":{"input_tokens":4}
                    }
                }),
            ),
            (
                "content_block_start",
                json!({
                    "type":"content_block_start",
                    "index":0,
                    "content_block":{"type":"text","text":""}
                }),
            ),
            (
                "content_block_delta",
                json!({
                    "type":"content_block_delta",
                    "index":0,
                    "delta":{"type":"text_delta","text":"hello"}
                }),
            ),
            (
                "content_block_start",
                json!({
                    "type":"content_block_start",
                    "index":1,
                    "content_block":{
                        "type":"tool_use",
                        "id":"call-read",
                        "name":upstream_tool_name,
                        "input":{"path":"a.txt"}
                    }
                }),
            ),
            (
                "message_delta",
                json!({
                    "type":"message_delta",
                    "delta":{"stop_reason":"tool_use"},
                    "usage":{"output_tokens":2}
                }),
            ),
            ("message_stop", json!({"type":"message_stop"})),
        ]
        .into_iter()
        .map(|(event, data)| format!("event: {event}\ndata: {data}\n\n"))
        .collect::<String>();
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                    sse.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        (
            request.path,
            authorization,
            api_key,
            version,
            account_id,
            body,
        )
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .header("chatgpt-account-id", "must-not-leak")
        .json(&json!({
            "model":model_alias(&provider_id, &model),
            "input":"hello",
            "stream":true,
            "tools":[{
                "type":"namespace",
                "name":"fs",
                "tools":[{
                    "type":"function",
                    "name":"read",
                    "description":"read a file",
                    "parameters":{"type":"object","properties":{"path":{"type":"string"}}}
                }]
            }]
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let events = response.text().await.unwrap();
    assert!(events.contains("response.output_text.delta"));
    assert!(events.contains("\"delta\":\"hello\""));
    assert!(events.contains("\"call_id\":\"call-read\""));
    assert!(events.contains("\"namespace\":\"fs\""));
    assert!(events.contains("\"name\":\"read\""));
    assert!(events.contains("\"input_tokens\":4"));
    assert!(events.contains("response.completed"));

    let (path, authorization, api_key, version, account_id, body) = upstream_task.await.unwrap();
    assert_eq!(path, "/v1/messages");
    assert_eq!(authorization, None);
    assert_eq!(api_key.as_deref(), Some("sk-upstream"));
    assert_eq!(version.as_deref(), Some("2023-06-01"));
    assert_eq!(account_id, None);
    assert_eq!(body["model"], "provider-model");
    assert_eq!(body["messages"][0]["content"][0]["text"], "hello");
    assert!(
        body["tools"][0]["name"]
            .as_str()
            .unwrap()
            .starts_with(NAMESPACE_UPSTREAM_TOOL_PREFIX)
    );
    router.stop().await.unwrap();
}

#[tokio::test]
async fn non_stream_anthropic_adapter_requests_upstream_stream_and_returns_json() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let (request_body_sent, request_body_received) = oneshot::channel();
    let (first_event_sent, first_event_observed) = oneshot::channel();
    let (release_upstream, wait_for_release) = oneshot::channel();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        request_body_sent.send(body.clone()).unwrap();
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        write_test_http_chunk(
            &mut stream,
            concat!(
                "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-internal-stream\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"provider-model\",\"content\":[],\"usage\":{\"input_tokens\":4}}}\n\n",
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"first-token\"}}\n\n"
            ),
        )
        .await;
        first_event_sent.send(()).unwrap();
        wait_for_release.await.unwrap();
        write_test_http_chunk(
            &mut stream,
            concat!(
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\" done\"}}\n\n",
                "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\n",
                "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
            ),
        )
        .await;
        stream.write_all(b"0\r\n\r\n").await.unwrap();
        body
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let mut client_task = tokio::spawn(async move {
        test_http_client()
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .json(&json!({
                "model": model_alias(&provider_id, &model),
                "input": "hello"
            }))
            .send()
            .await
            .unwrap()
    });
    let upstream_body = request_body_received.await.unwrap();
    assert_eq!(upstream_body["stream"], true);
    first_event_observed.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut client_task)
            .await
            .is_err(),
        "non-stream downstream response must wait for the complete upstream stream"
    );

    release_upstream.send(()).unwrap();
    let response = tokio::time::timeout(Duration::from_secs(2), client_task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let response = response.json::<Value>().await.unwrap();
    assert_eq!(response["output_text"], "first-token done");
    assert_eq!(response["usage"]["total_tokens"], 7);
    assert_eq!(upstream_task.await.unwrap()["stream"], true);
    router.stop().await.unwrap();
}

#[tokio::test]
async fn anthropic_route_bridges_apply_patch_custom_tool_and_stream_events() {
    const RAW_PATCH: &str =
        "*** Begin Patch\n*** Update File: README.md\n@@\n-old\n+new\n*** End Patch";

    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        let upstream_tool_name = body["tools"][0]["name"].as_str().unwrap().to_string();
        assert!(upstream_tool_name.starts_with(CUSTOM_UPSTREAM_TOOL_PREFIX));
        let wrapped_input = json!({"input":RAW_PATCH}).to_string();
        let sse = [
            (
                "message_start",
                json!({
                    "type":"message_start",
                    "message":{
                        "id":"msg-custom-stream",
                        "type":"message",
                        "role":"assistant",
                        "model":"claude-sonnet-test",
                        "content":[],
                        "usage":{"input_tokens":5}
                    }
                }),
            ),
            (
                "content_block_start",
                json!({
                    "type":"content_block_start",
                    "index":0,
                    "content_block":{
                        "type":"tool_use",
                        "id":"call-apply-patch",
                        "name":upstream_tool_name,
                        "input":{}
                    }
                }),
            ),
            (
                "content_block_delta",
                json!({
                    "type":"content_block_delta",
                    "index":0,
                    "delta":{
                        "type":"input_json_delta",
                        "partial_json":wrapped_input
                    }
                }),
            ),
            (
                "message_delta",
                json!({
                    "type":"message_delta",
                    "delta":{"stop_reason":"tool_use"},
                    "usage":{"output_tokens":3}
                }),
            ),
            ("message_stop", json!({"type":"message_stop"})),
        ]
        .into_iter()
        .map(|(event, data)| format!("event: {event}\ndata: {data}\n\n"))
        .collect::<String>();
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                    sse.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        body
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model":model_alias(&provider_id, &model),
            "input":"apply the patch",
            "stream":true,
            "tools":[{
                "type":"custom",
                "name":"apply_patch",
                "description":"Apply a patch to the workspace",
                "format":{
                    "type":"grammar",
                    "syntax":"lark",
                    "definition":"start: /[\\s\\S]+/"
                }
            }]
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let events = response.text().await.unwrap();
    assert!(events.contains("response.custom_tool_call_input.delta"));
    assert!(events.contains("response.custom_tool_call_input.done"));
    assert!(events.contains("\"type\":\"custom_tool_call\""));
    assert!(events.contains("\"name\":\"apply_patch\""));
    assert!(events.contains("*** Begin Patch"));
    assert!(!events.contains("response.function_call_arguments"));
    assert!(!events.contains(CUSTOM_UPSTREAM_TOOL_PREFIX));
    assert!(events.contains("response.completed"));

    let body = upstream_task.await.unwrap();
    assert_eq!(
        body["tools"][0]["input_schema"]["required"],
        json!(["input"])
    );
    assert_eq!(
        body["tools"][0]["input_schema"]["additionalProperties"],
        false
    );
    assert!(
        body["tools"][0]["description"]
            .as_str()
            .unwrap()
            .contains("\"syntax\":\"lark\"")
    );
    router.stop().await.unwrap();
}

#[tokio::test]
async fn anthropic_adapter_streams_mislabeled_sse_before_upstream_completes() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let (first_event_sent, first_event_observed) = oneshot::channel();
    let (release_upstream, wait_for_release) = oneshot::channel();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let _request = read_http_request(&mut stream).await.unwrap();
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        write_test_http_chunk(
            &mut stream,
            concat!(
                "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-progressive\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"provider-model\",\"content\":[],\"usage\":{\"input_tokens\":1}}}\n\n",
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"first-token\"}}\n\n"
            ),
        )
        .await;
        first_event_sent.send(()).unwrap();
        wait_for_release.await.unwrap();
        write_test_http_chunk(
            &mut stream,
            concat!(
                "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n",
                "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
            ),
        )
        .await;
        stream.write_all(b"0\r\n\r\n").await.unwrap();
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let mut response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model":model_alias(&provider_id, &model),
            "input":"hello",
            "stream":true,
        }))
        .send()
        .await
        .unwrap();
    first_event_observed.await.unwrap();
    let first_payload = tokio::time::timeout(Duration::from_secs(2), async {
        let mut payload = Vec::new();
        loop {
            let chunk = response.chunk().await.unwrap().unwrap();
            payload.extend_from_slice(&chunk);
            if String::from_utf8_lossy(&payload).contains("first-token") {
                break payload;
            }
        }
    })
    .await
    .unwrap();
    let first_payload = String::from_utf8_lossy(&first_payload);
    assert!(first_payload.contains("response.output_text.delta"));
    assert!(!first_payload.contains("response.completed"));

    release_upstream.send(()).unwrap();
    let mut remaining = Vec::new();
    while let Some(chunk) = response.chunk().await.unwrap() {
        remaining.extend_from_slice(&chunk);
    }
    assert!(String::from_utf8_lossy(&remaining).contains("response.completed"));

    upstream_task.await.unwrap();
    router.stop().await.unwrap();
}

#[test]
fn model_aliases_do_not_collapse_distinct_provider_ids() {
    assert_ne!(
        model_alias("team/relay", "shared-model"),
        model_alias("team_relay", "shared-model")
    );
    assert_eq!(
        model_alias("team/relay", "shared-model"),
        "team%2Frelay/shared-model"
    );
}

#[tokio::test]
async fn historical_alias_http_requests_survive_hot_route_removal() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let mut models = Vec::new();
        for _ in 0..2 {
            let (mut stream, _) = upstream.accept().await.unwrap();
            let request = read_http_request(&mut stream).await.unwrap();
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            models.push(body["model"].clone());
            write_json_response(&mut stream, 200, &json!({"model":body["model"]}))
                .await
                .unwrap();
        }
        models
    });
    let (mut config, _, model) = router_config(format!("http://{address}/v1"));
    let mut old = config.profiles[0].clone();
    old.id = "retired/route".into();
    config.profiles.push(old);
    config
        .selected_models_by_provider
        .insert("retired/route".into(), vec![model.clone()]);
    config = config.normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let client = test_http_client();
    for remove in [false, true] {
        if remove {
            config
                .profiles
                .retain(|profile| profile.id != "retired/route");
            config.selected_models_by_provider.remove("retired/route");
            router.update_config(&config);
        }
        let response = client
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .header("thread-id", "historical-thread")
            .json(&json!({"model":model_alias("retired/route", &model), "input":"hello"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert_eq!(response.json::<Value>().await.unwrap()["model"], model);
    }
    assert_eq!(
        upstream_task.await.unwrap(),
        vec![json!(model), json!(model)]
    );
    router.stop().await.unwrap();
}

#[tokio::test]
async fn router_rewrites_alias_and_keeps_upstream_credentials_private() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let authorization = request
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .map(|(_, value)| value.clone());
        let user_agent = incoming_header(&request, "user-agent").map(str::to_string);
        let originator = incoming_header(&request, "originator").map(str::to_string);
        let codex_window_id = incoming_header(&request, "x-codex-window-id").map(str::to_string);
        let account_id = incoming_header(&request, "chatgpt-account-id").map(str::to_string);
        let router_token = incoming_header(&request, ROUTER_AUTH_HEADER).map(str::to_string);
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        write_json_response(
            &mut stream,
            200,
            &json!({"object":"response","model":body["model"]}),
        )
        .await
        .unwrap();
        (
            request.path,
            authorization,
            user_agent,
            originator,
            codex_window_id,
            account_id,
            router_token,
            body,
        )
    });
    let (config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let alias = model_alias(&provider_id, &model);

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .header("user-agent", "codex_cli_rs/0.114.0")
        .header("originator", "codex_cli_rs")
        .header("x-codex-window-id", "window-123")
        .header("chatgpt-account-id", "must-not-leak")
        .json(&json!({"model":alias,"input":"hello","stream":true}))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(response.json::<Value>().await.unwrap()["model"], model);
    let (
        path,
        authorization,
        user_agent,
        originator,
        codex_window_id,
        account_id,
        router_token,
        body,
    ) = upstream_task.await.unwrap();
    assert_eq!(path, "/v1/responses");
    assert_eq!(authorization.as_deref(), Some("Bearer sk-upstream"));
    assert_eq!(user_agent.as_deref(), Some("codex_cli_rs/0.114.0"));
    assert_eq!(originator.as_deref(), Some("codex_cli_rs"));
    assert_eq!(codex_window_id.as_deref(), Some("window-123"));
    assert_eq!(account_id, None);
    assert_eq!(router_token, None);
    assert_eq!(body["model"], "provider-model");
    assert!(!body.to_string().contains(&endpoint.token));
    router.stop().await.unwrap();
}

#[tokio::test]
async fn third_party_native_route_replays_plaintext_agent_task_as_user_message() {
    let task = "Message Type: FINAL_ANSWER\n【自动化测试】只读分析这段协议文本，禁止修改文件。";
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        write_json_response(
            &mut stream,
            200,
            &json!({"object":"response","model":body["model"]}),
        )
        .await
        .unwrap();
        body
    });
    let (config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    // 原始模型名加线路提示头不触发模型改写和正文元数据清理，请求因此走
    // 原生直通的原始字节路径，发送前仍必须完成任务载荷归一化。
    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .header(
            TURN_METADATA_HEADER,
            json!({ROUTE_METADATA_KEY:provider_id}).to_string(),
        )
        .json(&json!({
            "model":model,
            "stream":true,
            "input":[
                {"role":"user","content":"continue"},
                {
                    "type":"agent_message",
                    "id":"amsg_1",
                    "author":"/root",
                    "recipient":"/root/child",
                    "content":[
                        {"type":"input_text","text":"Message Type: NEW_TASK\nPayload:\n"},
                        {"type":"encrypted_content","encrypted_content":task}
                    ]
                }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let body = upstream_task.await.unwrap();
    assert_eq!(body["model"], model);
    assert_eq!(
        body["input"][1],
        json!({
            "type":"message",
            "role":"user",
            "content":[
                {"type":"input_text","text":"Message Type: NEW_TASK\nPayload:\n"},
                {"type":"input_text","text":task}
            ]
        })
    );
    assert_eq!(
        body["input"][0],
        json!({"role":"user","content":"continue"})
    );
    router.stop().await.unwrap();
}

#[tokio::test]
async fn third_party_agent_messages_keep_roles_in_restored_http_fallback_history() {
    let case = "【自动化测试】协作消息经 WebSocket 回退 HTTP 后保留完整正文和角色";
    let task = "Message Type: FINAL_ANSWER\n请分析这段协议文本。";
    let followup = "Message Type: FINAL_ANSWER\n继续核对消息方向。";
    let reply = json!({
        "type":"message", "role":"assistant",
        "content":[{"type":"output_text","text":"已完成第一轮核对。"}]
    });
    let upstream_reply = reply.clone();
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = upstream.local_addr().unwrap();
    let upstream_task =
        tokio::spawn(async move {
            let (stream, _) = upstream.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let WebSocketMessage::Text(first) = socket.next().await.unwrap().unwrap() else {
                panic!("{case}：上游应收到首次请求");
            };
            socket
                .send(WebSocketMessage::Text(
                    json!({
                        "type":"response.completed", "response":{
                            "id":"resp-agent-first", "status":"completed", "output":[upstream_reply]
                        }
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
            let WebSocketMessage::Text(second) = socket.next().await.unwrap().unwrap() else {
                panic!("{case}：上游应收到续接请求");
            };
            socket.send(WebSocketMessage::Text(json!({
            "type":"error", "status":400, "error":{
                "type":"invalid_request_error", "code":"unsupported_persisted_item_context",
                "message":"Persisted context cannot be replayed"
            }
        }).to_string().into())).await.unwrap();
            let (mut http, _) = tokio::time::timeout(Duration::from_secs(5), upstream.accept())
                .await
                .unwrap()
                .unwrap();
            let request = read_http_request(&mut http).await.unwrap();
            assert_eq!(request.method, "POST", "{case}");
            assert_eq!(request.path, "/v1/responses", "{case}");
            write_static_response(
                &mut http,
                "text/event-stream",
                format!(
                    "data: {}\n\n",
                    json!({
                        "type":"response.completed", "response":{
                            "id":"resp-agent-http", "status":"completed", "output":[]
                        }
                    })
                )
                .as_bytes(),
            )
            .await
            .unwrap();
            (
                serde_json::from_str::<Value>(&first).unwrap(),
                serde_json::from_str::<Value>(&second).unwrap(),
                serde_json::from_slice::<Value>(&request.body).unwrap(),
            )
        });
    let (mut config, provider, model) = router_config(format!("http://{address}/v1"));
    config.profiles[0].supports_websockets = true;
    let router = LocalRouter::start(&config).await.unwrap();
    let mut client = connect_router_websocket(&router.endpoint()).await;
    let alias = model_alias(&provider, &model);
    let agent_input = |message_type: &str, payload: &str| {
        json!({
            "type":"agent_message", "author":"/root", "recipient":"/root/child",
            "content":[
                {"type":"input_text","text":format!("Message Type: {message_type}\nPayload:\n")},
                {"type":"encrypted_content","encrypted_content":payload}
            ]
        })
    };
    client
        .send(WebSocketMessage::Text(
            json!({
                "type":"response.create", "model":alias,
                "input":[agent_input("NEW_TASK", task)]
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let first_events = read_router_websocket_turn(&mut client).await;
    assert_eq!(
        first_events.last().unwrap()["response"]["id"],
        "resp-agent-first",
        "{case}"
    );
    client
        .send(WebSocketMessage::Text(
            json!({
                "type":"response.create", "model":alias, "previous_response_id":"resp-agent-first",
                "input":[agent_input("MESSAGE", followup)]
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let events = read_router_websocket_turn(&mut client).await;
    assert_eq!(
        events.last().unwrap()["response"]["id"],
        "resp-agent-http",
        "{case}"
    );
    assert!(
        events
            .iter()
            .all(|event| !responses_event_is_failure(event)),
        "{case}：{events:?}"
    );
    let (first, second, http) = upstream_task.await.unwrap();
    let expected_task = json!({"type":"message", "role":"user", "content":[
        {"type":"input_text","text":"Message Type: NEW_TASK\nPayload:\n"},
        {"type":"input_text","text":task}
    ]});
    let expected_followup = json!({"type":"message", "role":"user", "content":[
        {"type":"input_text","text":"Message Type: MESSAGE\nPayload:\n"},
        {"type":"input_text","text":followup}
    ]});
    assert_eq!(first["input"], json!([expected_task.clone()]), "{case}");
    assert_eq!(second["previous_response_id"], "resp-agent-first", "{case}");
    assert_eq!(
        second["input"],
        json!([expected_followup.clone()]),
        "{case}"
    );
    assert!(http.get("previous_response_id").is_none(), "{case}");
    assert!(http.get("type").is_none(), "{case}");
    assert_eq!(http["model"], model, "{case}");
    assert_eq!(http["stream"], true, "{case}");
    assert_eq!(
        http["input"],
        json!([expected_task, reply, expected_followup]),
        "{case}"
    );
    client.close(None).await.unwrap();
    router.stop().await.unwrap();
}

#[tokio::test]
async fn chat_completions_route_rewrites_plaintext_agent_payload_before_conversion() {
    let task = "只读核对任务（第 3 轮）。禁止写入任何文件，完成后给出结论。";
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        write_json_response(
            &mut stream,
            200,
            &json!({
                "id":"chatcmpl-agent-payload",
                "created":123,
                "model":body["model"],
                "choices":[{
                    "message":{"role":"assistant","content":"received"},
                    "finish_reason":"stop"
                }],
                "usage":{"prompt_tokens":4,"completion_tokens":2,"total_tokens":6}
            }),
        )
        .await
        .unwrap();
        (request.path, body)
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model":model_alias(&provider_id, &model),
            "input":[
                {"role":"user","content":"continue"},
                {
                    "type":"agent_message",
                    "id":"amsg_3",
                    "author":"/root",
                    "recipient":"/root/child",
                    "content":[
                        {"type":"input_text","text":"Message Type: NEW_TASK\nPayload:\n"},
                        {"type":"encrypted_content","encrypted_content":task}
                    ]
                }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.json::<Value>().await.unwrap()["output_text"],
        "received"
    );

    let (path, body) = upstream_task.await.unwrap();
    assert_eq!(path, "/v1/chat/completions");
    let sent_messages = body["messages"].as_array().unwrap();
    // 主代理派发的 NEW_TASK 必须作为用户消息回放，任务正文以可见文本出现在
    // 该消息里；协议转换不能把 encrypted_content 直接丢弃。
    let agent_message = sent_messages
        .iter()
        .find(|message| message.to_string().contains("Message Type: NEW_TASK"))
        .expect("上游必须收到包含任务头部的协作消息");
    assert_eq!(agent_message["role"], "user");
    assert!(
        agent_message.to_string().contains(task),
        "协作消息必须包含完整任务正文，实际收到：{agent_message}"
    );
    router.stop().await.unwrap();
}

#[tokio::test]
async fn anthropic_route_replays_agent_task_as_user_message_before_send() {
    let task = "只读核对任务（第 4 轮）。禁止写入任何文件，完成后给出结论。";
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        let sse = [
            (
                "message_start",
                json!({
                    "type":"message_start",
                    "message":{
                        "id":"msg-agent-task",
                        "type":"message",
                        "role":"assistant",
                        "model":"provider-model",
                        "content":[],
                        "usage":{"input_tokens":4}
                    }
                }),
            ),
            (
                "content_block_start",
                json!({
                    "type":"content_block_start",
                    "index":0,
                    "content_block":{"type":"text","text":""}
                }),
            ),
            (
                "content_block_delta",
                json!({
                    "type":"content_block_delta",
                    "index":0,
                    "delta":{"type":"text_delta","text":"received"}
                }),
            ),
            (
                "message_delta",
                json!({
                    "type":"message_delta",
                    "delta":{"stop_reason":"end_turn"},
                    "usage":{"output_tokens":2}
                }),
            ),
            ("message_stop", json!({"type":"message_stop"})),
        ]
        .into_iter()
        .map(|(event, data)| format!("event: {event}\ndata: {data}\n\n"))
        .collect::<String>();
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                    sse.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        (request.path, body)
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model":model_alias(&provider_id, &model),
            "stream":true,
            "input":[
                {"role":"user","content":"continue"},
                {
                    "type":"agent_message",
                    "id":"amsg_4",
                    "author":"/root",
                    "recipient":"/root/child",
                    "content":[
                        {"type":"input_text","text":"Message Type: NEW_TASK\nTask name: /root/child\nSender: /root\nPayload:\n"},
                        {"type":"encrypted_content","encrypted_content":task}
                    ]
                },
                {
                    "type":"agent_message",
                    "id":"amsg_5",
                    "author":"/root/child",
                    "recipient":"/root",
                    "content":[
                        {"type":"input_text","text":"Message Type: FINAL_ANSWER\nTask name: /root/child\nSender: /root/child\nPayload:\n"},
                        {"type":"encrypted_content","encrypted_content":"已完成"}
                    ]
                }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let events = response.text().await.unwrap();
    assert!(events.contains("response.completed"));

    let (path, body) = upstream_task.await.unwrap();
    assert_eq!(path, "/v1/messages");
    let messages = body["messages"].as_array().unwrap();
    // DeepSeek 走 Anthropic Messages，任务必须作为用户消息到达上游，否则模型
    // 只会看到一段助手历史，从而报告任务正文缺失。
    let task_message = messages
        .iter()
        .find(|message| message.to_string().contains("Message Type: NEW_TASK"))
        .expect("上游必须收到包含任务头部的协作消息");
    assert_eq!(task_message["role"], "user");
    assert!(
        task_message.to_string().contains(task),
        "任务正文必须以可见文本出现在用户消息中，实际收到：{task_message}"
    );
    let completion_message = messages
        .iter()
        .find(|message| message.to_string().contains("Message Type: FINAL_ANSWER"))
        .expect("上游必须收到子代理答复");
    assert_eq!(completion_message["role"], "assistant");
    router.stop().await.unwrap();
}

#[tokio::test]
async fn upstream_websocket_requests_rewrite_plaintext_agent_payloads() {
    let task = "Message Type: FINAL_ANSWER\n【自动化测试】只读分析这段协议文本，禁止派生子代理。";
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (stream, _) = upstream.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let message = socket.next().await.unwrap().unwrap();
        let WebSocketMessage::Text(text) = message else {
            panic!("上游 WebSocket 应收到 response.create 文本消息");
        };
        socket
            .send(WebSocketMessage::Text(
                json!({
                    "type":"response.completed",
                    "response":{"id":"resp-1","object":"response","status":"completed","output":[]}
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
        serde_json::from_str::<Value>(&text).unwrap()
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].supports_websockets = true;
    let router = LocalRouter::start(&config).await.unwrap();
    let mut client = connect_router_websocket(&router.endpoint()).await;

    client
        .send(WebSocketMessage::Text(
            json!({
                "type":"response.create",
                "model":model_alias(&provider_id, &model),
                "input":[
                    {"role":"user","content":"continue"},
                    {
                        "type":"agent_message",
                        "id":"amsg_2",
                        "author":"/root",
                        "recipient":"/root/child",
                        "content":[
                            {"type":"input_text","text":"Message Type: NEW_TASK\nPayload:\n"},
                            {"type":"encrypted_content","encrypted_content":task}
                        ]
                    }
                ]
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let mut terminal = false;
    while !terminal {
        let message = tokio::time::timeout(Duration::from_secs(5), client.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let WebSocketMessage::Text(text) = message {
            terminal = responses_event_is_terminal(&serde_json::from_str::<Value>(&text).unwrap());
        }
    }

    let body = upstream_task.await.unwrap();
    assert_eq!(
        body["input"][1],
        json!({
            "type":"message",
            "role":"user",
            "content":[
                {"type":"input_text","text":"Message Type: NEW_TASK\nPayload:\n"},
                {"type":"input_text","text":task}
            ]
        })
    );
    client.close(None).await.unwrap();
    router.stop().await.unwrap();
}

#[tokio::test]
async fn route_header_overrides_replace_and_remove_forwarded_headers() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let user_agent = incoming_header(&request, "user-agent").map(str::to_string);
        let originator = incoming_header(&request, "originator").map(str::to_string);
        let request_id = incoming_header(&request, "x-codey-request-id").map(str::to_string);
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        write_json_response(
            &mut stream,
            200,
            &json!({"object":"response","model":body["model"]}),
        )
        .await
        .unwrap();
        (user_agent, originator, request_id)
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    let headers = &mut config.profiles[0].model_request_headers;
    headers.insert("user-agent".into(), "Codex Desktop/0.153.4".into());
    // 空值（前端的 null）表示从上游请求中移除该请求头，而不是发送空值头。
    // x-codey-request-id 不配置覆盖：Codey 内部请求 ID 默认就不得发往上游。
    headers.insert("originator".into(), String::new());
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let alias = model_alias(&provider_id, &model);

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .header("user-agent", "codex_cli_rs/0.114.0")
        .header("originator", "codex_cli_rs")
        .json(&json!({"model":alias,"input":"hello"}))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let (user_agent, originator, request_id) = upstream_task.await.unwrap();
    assert_eq!(user_agent.as_deref(), Some("Codex Desktop/0.153.4"));
    assert_eq!(originator, None);
    assert_eq!(request_id, None);
    router.stop().await.unwrap();
}

#[tokio::test]
async fn routing_hint_reaches_upstream_with_the_restored_model_name() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let routing_hint = incoming_header(&request, "x-codex-routing-hint").map(str::to_string);
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        write_json_response(
            &mut stream,
            200,
            &json!({"object":"response","model":body["model"]}),
        )
        .await
        .unwrap();
        (routing_hint, body["model"].as_str().unwrap().to_string())
    });
    let (config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let alias = model_alias(&provider_id, &model);

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .header(
            "x-codex-routing-hint",
            format!("model={alias};tier=default"),
        )
        .json(&json!({"model":alias,"input":"hello"}))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let (routing_hint, upstream_model) = upstream_task.await.unwrap();
    assert_eq!(upstream_model, model);
    // 路由提示必须和请求体里已还原的上游模型名一致，不能把线路别名泄给上游。
    assert_eq!(
        routing_hint.as_deref(),
        Some("model=provider-model;tier=default")
    );
    router.stop().await.unwrap();
}

#[tokio::test]
async fn route_upstream_proxy_carries_requests_through_the_proxy() {
    let proxy = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let proxy_address = proxy.local_addr().unwrap();
    let proxy_task = tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        write_json_response(
            &mut stream,
            200,
            &json!({"object":"response","model":body["model"]}),
        )
        .await
        .unwrap();
        request.path
    });
    // 上游域名不可解析：请求只有经过代理（绝对形式请求行）才能成功。
    let (mut config, provider_id, model) =
        router_config("http://codey-proxy-test.invalid/v1".into());
    config.profiles[0].upstream_proxy = format!("http://{proxy_address}");
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({"model":model_alias(&provider_id, &model),"input":"hello"}))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(response.json::<Value>().await.unwrap()["model"], model);
    let proxied_path = proxy_task.await.unwrap();
    assert_eq!(proxied_path, "http://codey-proxy-test.invalid/v1/responses");
    // 配置了上游代理的线路不使用上游 WebSocket，即使线路声明支持。
    config.profiles[0].supports_websockets = true;
    let snapshot = RouterSnapshot::from_config(&config);
    assert!(
        snapshot
            .routes
            .values()
            .all(|route| !route.supports_websockets)
    );
    config.profiles[0].upstream_proxy = String::new();
    let snapshot = RouterSnapshot::from_config(&config);
    assert!(
        snapshot
            .routes
            .values()
            .any(|route| route.supports_websockets)
    );
    router.stop().await.unwrap();
}

#[tokio::test]
async fn upstream_response_headers_reach_the_downstream_client() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        let response = json!({"object":"response","model":body["model"]}).to_string();
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nx-codex-turn-state: sticky-token\r\nx-models-etag: etag-1\r\nx-codey-request-id: forged-by-upstream\r\nconnection: close\r\n\r\n{response}",
                    response.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    let (config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({"model":model_alias(&provider_id, &model),"input":"hello"}))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    // Codex 依赖粘性路由令牌等端到端响应头；传输层头由本地路由自行管理，
    // x-codey-request-id 以本地路由生成的值为准，不接受上游伪造。
    assert_eq!(
        response
            .headers()
            .get("x-codex-turn-state")
            .and_then(|value| value.to_str().ok()),
        Some("sticky-token")
    );
    assert_eq!(
        response
            .headers()
            .get("x-models-etag")
            .and_then(|value| value.to_str().ok()),
        Some("etag-1")
    );
    let request_id = response
        .headers()
        .get("x-codey-request-id")
        .and_then(|value| value.to_str().ok())
        .unwrap();
    assert_ne!(request_id, "forged-by-upstream");
    assert_eq!(
        response
            .headers()
            .get_all(reqwest::header::CONTENT_TYPE)
            .iter()
            .count(),
        1
    );
    assert_eq!(response.json::<Value>().await.unwrap()["model"], model);
    upstream_task.await.unwrap();
    router.stop().await.unwrap();
}

#[tokio::test]
async fn auto_review_misc_requests_do_not_replace_main_thread_bindings() {
    for dedicated in [false, true] {
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = upstream.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            for _ in 0..4 {
                let (mut stream, _) = upstream.accept().await.unwrap();
                let request = read_http_request(&mut stream).await.unwrap();
                let authorization = request
                    .headers
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
                    .map(|(_, value)| value.clone())
                    .unwrap();
                write_json_response(
                    &mut stream,
                    200,
                    &json!({"object":"response", "authorization":authorization}),
                )
                .await
                .unwrap();
            }
        });
        let (mut config, provider_id, model) = router_config(format!("http://{address}/v1"));
        let mut other = config.profiles[0].clone();
        other.id = "route-b".into();
        other.api_key = "sk-review".into();
        other.supports_auto_review = dedicated;
        config.selected_models_by_provider.insert(
            other.provider_id().into(),
            vec![model.clone(), "housekeeping".into()],
        );
        config.profiles.push(other);
        config.misc_model = "route-b/housekeeping".into();
        let router = LocalRouter::start(&config).await.unwrap();
        let endpoint = router.endpoint();
        let client = test_http_client_builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        for (requested, thread, hint, expected) in [
            (
                model_alias(&provider_id, &model),
                "main-thread",
                None,
                "Bearer sk-upstream",
            ),
            (
                CODEX_AUTO_REVIEW_MODEL.into(),
                "main-thread",
                Some("route-b"),
                "Bearer sk-review",
            ),
            (model.clone(), "main-thread", None, "Bearer sk-upstream"),
            (model.clone(), "child-thread", None, "Bearer sk-upstream"),
        ] {
            let mut request = client
                .post(format!("{}/responses", endpoint.base_url))
                .bearer_auth(&endpoint.token)
                .header("thread-id", thread)
                .header("session-id", "main-session")
                .json(&json!({"model":requested,"input":"test"}));
            if let Some(hint) = hint {
                request = request.header(
                    TURN_METADATA_HEADER,
                    json!({ROUTE_METADATA_KEY:hint}).to_string(),
                );
            }
            let response = request.send().await.unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::OK);
            assert_eq!(
                response.json::<Value>().await.unwrap()["authorization"],
                expected,
                "dedicated={dedicated}, thread={thread}"
            );
        }
        upstream_task.await.unwrap();
        router.stop().await.unwrap();
    }
}

#[tokio::test]
async fn raw_model_metadata_selects_an_ambiguous_route_and_binds_the_thread() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let mut bodies = Vec::new();
        for _ in 0..2 {
            let (mut stream, _) = upstream.accept().await.unwrap();
            let request = read_http_request(&mut stream).await.unwrap();
            let body = serde_json::from_slice::<Value>(&request.body).unwrap();
            assert_eq!(body["model"], "provider-model");
            write_json_response(
                &mut stream,
                200,
                &json!({"object":"response","model":body["model"]}),
            )
            .await
            .unwrap();
            bodies.push(body);
        }
        bodies
    });
    let (mut config, _, model) = router_config("http://127.0.0.1:9/v1".into());
    let mut route_b = config.profiles[0].clone();
    route_b.id = "route-b".into();
    route_b.name = "Relay B".into();
    route_b.base_url = format!("http://{upstream_address}/v1");
    route_b.api_key = "sk-route-b".into();
    route_b.normalize();
    let provider_b = route_b.provider_id().to_string();
    config.profiles.push(route_b);
    config
        .selected_models_by_provider
        .insert(provider_b.clone(), vec![model.clone()]);
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let client = test_http_client();
    let turn_metadata = json!({
        ROUTE_METADATA_KEY: provider_b,
        "preserved": "yes"
    })
    .to_string();

    let first = client
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .header("thread-id", "thread-route-b")
        .header(TURN_METADATA_HEADER, &turn_metadata)
        .json(&json!({
            "model": model,
            "input": "first",
            "client_metadata": {
                "x-codex-turn-metadata": turn_metadata,
                "preserved": "body"
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), reqwest::StatusCode::OK);

    let second = client
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .header("thread-id", "thread-route-b")
        .json(&json!({"model":"provider-model","input":"second"}))
        .send()
        .await
        .unwrap();
    assert_eq!(second.status(), reqwest::StatusCode::OK);

    let ambiguous = client
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .header("thread-id", "unbound-thread")
        .json(&json!({"model":"provider-model","input":"ambiguous"}))
        .send()
        .await
        .unwrap();
    assert_eq!(ambiguous.status(), reqwest::StatusCode::NOT_FOUND);
    assert!(
        ambiguous.json::<Value>().await.unwrap()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("缺少明确")
    );

    let bodies = upstream_task.await.unwrap();
    let nested = bodies[0]["client_metadata"][TURN_METADATA_HEADER]
        .as_str()
        .and_then(|metadata| serde_json::from_str::<Value>(metadata).ok())
        .unwrap();
    assert!(nested.get(ROUTE_METADATA_KEY).is_none());
    assert_eq!(nested["preserved"], "yes");
    assert_eq!(bodies[0]["client_metadata"]["preserved"], "body");
    router.stop().await.unwrap();
}

#[tokio::test]
async fn route_updates_affect_only_later_requests_and_keep_inflight_streams_pinned() {
    let upstream_a = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_a_address = upstream_a.local_addr().unwrap();
    let upstream_b = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_b_address = upstream_b.local_addr().unwrap();
    let (release_a, wait_for_release_a) = tokio::sync::oneshot::channel();
    let upstream_a_task = tokio::spawn(async move {
        let (mut stream, _) = upstream_a.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        assert_eq!(body["model"], "provider-model");
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let first = b"data: {\"type\":\"response.created\",\"source\":\"a\",\"phase\":1}\n\n";
        stream
            .write_all(format!("{:x}\r\n", first.len()).as_bytes())
            .await
            .unwrap();
        stream.write_all(first).await.unwrap();
        stream.write_all(b"\r\n").await.unwrap();
        stream.flush().await.unwrap();
        wait_for_release_a.await.unwrap();
        let second = b"data: {\"type\":\"response.completed\",\"source\":\"a\",\"phase\":2}\n\n";
        stream
            .write_all(format!("{:x}\r\n", second.len()).as_bytes())
            .await
            .unwrap();
        stream.write_all(second).await.unwrap();
        stream.write_all(b"\r\n0\r\n\r\n").await.unwrap();
    });
    let upstream_b_task = tokio::spawn(async move {
        let (mut stream, _) = upstream_b.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        write_json_response(
            &mut stream,
            200,
            &json!({"object":"response","source":"b","model":body["model"]}),
        )
        .await
        .unwrap();
    });
    let (config, provider_id, model) = router_config(format!("http://{upstream_a_address}/v1"));
    let alias = model_alias(&provider_id, &model);
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let client = test_http_client();

    let mut first_response = client
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({"model":alias,"input":"first","stream":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(first_response.status(), reqwest::StatusCode::OK);
    let first_payload = tokio::time::timeout(Duration::from_secs(5), async {
        let mut payload = Vec::new();
        loop {
            let chunk = first_response.chunk().await.unwrap().unwrap();
            payload.extend_from_slice(&chunk);
            if String::from_utf8_lossy(&payload).contains("\"phase\":1") {
                break payload;
            }
        }
    })
    .await
    .unwrap();
    assert!(String::from_utf8_lossy(&first_payload).contains("\"source\":\"a\""));

    let mut updated = config.clone();
    updated.profiles[0].base_url = format!("http://{upstream_b_address}/v1");
    router.update_config(&updated);
    let second_response = client
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({"model":alias,"input":"second","stream":false}))
        .send()
        .await
        .unwrap();
    assert_eq!(second_response.status(), reqwest::StatusCode::OK);
    let second_body = second_response.json::<Value>().await.unwrap();
    assert_eq!(second_body["source"], "b");
    assert_eq!(second_body["model"], "provider-model");

    release_a.send(()).unwrap();
    let mut remaining_first_payload = Vec::new();
    while let Some(chunk) = first_response.chunk().await.unwrap() {
        remaining_first_payload.extend_from_slice(&chunk);
    }
    let remaining_first_payload = String::from_utf8_lossy(&remaining_first_payload);
    assert!(remaining_first_payload.contains("\"source\":\"a\""));
    assert!(remaining_first_payload.contains("\"phase\":2"));
    assert!(!remaining_first_payload.contains("\"source\":\"b\""));

    upstream_a_task.await.unwrap();
    upstream_b_task.await.unwrap();
    router.stop().await.unwrap();
}

#[test]
fn upstream_authority_omits_credentials_paths_and_queries() {
    assert_eq!(
        upstream_authority("https://user:secret@relay.example:8443/private/v1?token=hidden"),
        "relay.example:8443"
    );
}

#[tokio::test]
async fn non_stream_transport_error_response_preserves_http_status_and_text() {
    let (mut reader, mut writer) = tokio::io::duplex(4096);

    write_text_error_response(
        &mut writer,
        424,
        "upstream_unreachable",
        "Codey 线路「Relay」无法连接上游 relay.example:8443",
    )
    .await
    .unwrap();
    drop(writer);

    let mut response = String::new();
    reader.read_to_string(&mut response).await.unwrap();
    assert!(response.starts_with("HTTP/1.1 424 Failed Dependency\r\n"));
    assert!(response.contains("content-type: text/plain; charset=utf-8\r\n"));
    assert!(response.contains("Codey 线路「Relay」无法连接上游 relay.example:8443"));
    assert!(response.contains("错误码：upstream_unreachable"));
}

#[tokio::test]
async fn request_log_resolves_model_identity_before_http_websocket_and_image_rejections() {
    let logs = tempfile::tempdir().unwrap();
    let (mut config, provider_id, model) = router_config("http://127.0.0.1:9/v1".into());
    let alias = model_alias(&provider_id, &model);
    let raw_model = "vendor/raw-model";
    config
        .selected_models_by_provider
        .get_mut(&provider_id)
        .unwrap()
        .push(raw_model.into());
    config
        .model_alias_history
        .insert(alias.clone(), "outdated-model".into());
    config
        .model_alias_history
        .insert("retired/model".into(), model.clone());
    config
        .model_alias_history
        .insert(raw_model.into(), "wrongly-stripped-model".into());
    config.route_request_log.enabled = true;
    config.route_request_log.backend = RouteRequestLogBackend::Sqlite;
    let router = LocalRouter::start_with_logger(
        &config,
        Arc::new(RouteRequestLogController::with_root(
            logs.path().to_path_buf(),
        )),
    )
    .await
    .unwrap();
    let endpoint = router.endpoint();
    let client = test_http_client_builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let mut socket = connect_router_websocket(&endpoint).await;
    let cases = [
        (alias.as_str(), model.as_str()),
        ("retired/model", model.as_str()),
        (raw_model, raw_model),
        ("unknown/namespace/model", "unknown/namespace/model"),
    ];
    for (requested, _) in cases {
        let mut body = json!({
            "model": requested, "input": "test", "prompt": "test",
            "client_metadata": {ROUTE_METADATA_KEY: 123}
        });
        for path in ["responses", "images/generations"] {
            let response = client
                .post(format!("{}/{path}", endpoint.base_url))
                .bearer_auth(&endpoint.token)
                .json(&body)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
            assert_eq!(
                response.json::<Value>().await.unwrap()["error"]["code"],
                "route_metadata_invalid"
            );
        }
        body["type"] = "response.create".into();
        socket
            .send(WebSocketMessage::Text(body.to_string().into()))
            .await
            .unwrap();
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let WebSocketMessage::Text(text) = message else {
            panic!("expected failure event")
        };
        let event: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(event["type"], "response.failed");
        assert_eq!(
            event["response"]["error"]["codey"]["errorCode"],
            "route_metadata_invalid"
        );
    }
    socket.close(None).await.unwrap();
    router.stop().await.unwrap();
    let page = crate::route_request_log::query_route_request_logs(
        logs.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery::default(),
    )
    .unwrap();
    assert_eq!(page.total, 12);
    for (requested, expected) in cases {
        let items = page
            .items
            .iter()
            .filter(|item| item.requested_model == requested)
            .collect::<Vec<_>>();
        assert_eq!(items.len(), 3);
        for item in items {
            assert_eq!(item.model.as_deref(), Some(expected));
            assert_eq!(item.error_code.as_deref(), Some("route_metadata_invalid"));
            assert!(item.provider.is_none());
            assert!(item.upstream_authority.is_none());
            assert!(item.upstream_transport.is_none());
            assert!(item.upstream_attempts.is_empty());
        }
    }

    // 在临时库中还原旧日志格式，验证页面 API 也使用当前与历史别名。
    let connection =
        rusqlite::Connection::open(logs.path().join("route-requests.sqlite3")).unwrap();
    connection
        .execute(
            "UPDATE route_request_logs SET model = CASE
                WHEN request_kind = 'images_generations' THEN requested_model
                ELSE NULL END",
            [],
        )
        .unwrap();
    drop(connection);
    let router = LocalRouter::start_with_logger(
        &config,
        Arc::new(RouteRequestLogController::with_root(
            logs.path().to_path_buf(),
        )),
    )
    .await
    .unwrap();
    let endpoint = router.endpoint();
    let response = client
        .post(format!(
            "{}/codey/api/query_route_request_log_stats",
            endpoint.base_url.trim_end_matches("/v1")
        ))
        .header(ROUTER_AUTH_HEADER, &endpoint.token)
        .json(&json!({"allTime": true, "groupBy": "model"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let stats = response.json::<Value>().await.unwrap();
    assert_eq!(stats["total"], 12);
    let groups = stats["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 3);
    let model_group = groups.iter().find(|group| group["key"] == model).unwrap();
    assert_eq!(model_group["total"], 6);
    assert!(model_group["totalTokensSum"].is_null());
    assert_eq!(model_group["totalTokensKnownCount"], 0);
    router.stop().await.unwrap();
}

#[tokio::test]
async fn router_image_aliases_rewrite_the_upstream_body_and_preserve_raw_models() {
    let logs = tempfile::tempdir().unwrap();
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = upstream.local_addr().unwrap();
    let (mut config, provider_id, text_model) = router_config(format!("http://{address}/v1"));
    let image_model = "vendor/gpt-image-2";
    let nested_model = model_alias(&provider_id, &text_model);
    config
        .selected_models_by_provider
        .get_mut(&provider_id)
        .unwrap()
        .extend([image_model.to_string(), nested_model.clone()]);
    config.default_model = model_alias(&provider_id, &text_model);
    config
        .model_alias_history
        .insert("retired/image-model".into(), image_model.into());
    config
        .model_alias_history
        .insert(image_model.into(), "wrongly-stripped-image-model".into());
    config.route_request_log.enabled = true;
    config.route_request_log.backend = RouteRequestLogBackend::Sqlite;
    let alias = model_alias(&provider_id, image_model);
    let nested_alias = model_alias(&provider_id, &nested_model);
    let cases = [
        ("generations", alias.as_str(), image_model),
        ("edits", alias.as_str(), image_model),
        ("generations", "retired/image-model", image_model),
        ("generations", image_model, image_model),
        ("edits", "unknown/image-model", "unknown/image-model"),
        ("generations", nested_alias.as_str(), nested_model.as_str()),
    ];
    let count = cases.len();
    let upstream_task = tokio::spawn(async move {
        let mut captured = Vec::new();
        for _ in 0..count {
            let (mut stream, _) = upstream.accept().await.unwrap();
            let request = read_http_request(&mut stream).await.unwrap();
            captured.push((request.path, request.body));
            write_json_response(&mut stream, 200, &json!({"created":1,"data":[]}))
                .await
                .unwrap();
        }
        captured
    });
    let router = LocalRouter::start_with_logger(
        &config,
        Arc::new(RouteRequestLogController::with_root(
            logs.path().to_path_buf(),
        )),
    )
    .await
    .unwrap();
    let endpoint = router.endpoint();
    let client = test_http_client_builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let mut originals = Vec::new();
    for (path, requested, _) in cases {
        let original =
            format!("{{ \n \"model\": {requested:?}, \"prompt\": \"draw an otter\" }}\n");
        let response = client
            .post(format!("{}/images/{path}", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .header(CONTENT_TYPE, "application/json")
            .body(original.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        response.bytes().await.unwrap();
        originals.push(original);
    }
    let captured = tokio::time::timeout(Duration::from_secs(5), upstream_task)
        .await
        .unwrap()
        .unwrap();
    router.stop().await.unwrap();
    let page = crate::route_request_log::query_route_request_logs(
        logs.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery::default(),
    )
    .unwrap();
    assert_eq!(page.total, count as u64);
    for (((path, requested, expected), (upstream_path, bytes)), original) in
        cases.into_iter().zip(captured).zip(originals)
    {
        assert_eq!(upstream_path, format!("/v1/images/{path}"));
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["model"], expected);
        assert_eq!(body["prompt"], "draw an otter");
        if requested == expected {
            assert_eq!(bytes, original.as_bytes());
        }
        let item = page
            .items
            .iter()
            .find(|item| item.requested_model == requested)
            .unwrap();
        assert_eq!(item.model.as_deref(), Some(expected));
        assert_eq!(item.provider.as_deref(), Some(provider_id.as_str()));
    }
}

#[tokio::test]
async fn router_image_aliases_keep_the_selected_route_despite_replayed_metadata() {
    let logs = tempfile::tempdir().unwrap();
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = upstream.local_addr().unwrap();
    let (mut config, provider_a, text_model) = router_config(format!("http://{address}/a/v1"));
    let mut route_b = config.profiles[0].clone();
    route_b.id = "route-b".into();
    route_b.base_url = format!("http://{address}/b/v1");
    config.profiles.push(route_b);
    let image_model = "vendor/gpt-image-2";
    let nested_model = model_alias(&provider_a, &text_model);
    config
        .selected_models_by_provider
        .get_mut(&provider_a)
        .unwrap()
        .extend([image_model.to_string(), nested_model.clone()]);
    config
        .selected_models_by_provider
        .insert("route-b".into(), vec![text_model.clone()]);
    config.default_model = model_alias("route-b", &text_model);
    config
        .model_alias_history
        .insert("retired/image-model".into(), image_model.into());
    config.route_request_log.enabled = true;
    config.route_request_log.backend = RouteRequestLogBackend::Sqlite;
    let alias = model_alias(&provider_a, image_model);
    let nested_alias = model_alias(&provider_a, &nested_model);
    let cases = [
        // 当前别名优先于有效、缺失、相同和相互冲突的旧线路提示。
        (
            "generations",
            alias.as_str(),
            "route-b",
            "route-b",
            "a",
            image_model,
        ),
        (
            "edits",
            alias.as_str(),
            "deleted-route",
            "deleted-route",
            "a",
            image_model,
        ),
        (
            "generations",
            alias.as_str(),
            provider_a.as_str(),
            provider_a.as_str(),
            "a",
            image_model,
        ),
        (
            "edits",
            alias.as_str(),
            "route-b",
            provider_a.as_str(),
            "a",
            image_model,
        ),
        // 原始与历史模型仍服从明确线路提示，图片模型不必登记于该线路。
        (
            "generations",
            "gpt-image-2",
            "route-b",
            "route-b",
            "b",
            "gpt-image-2",
        ),
        (
            "edits",
            "retired/image-model",
            "route-b",
            "route-b",
            "b",
            image_model,
        ),
        (
            "generations",
            image_model,
            "route-b",
            "route-b",
            "b",
            image_model,
        ),
        (
            "edits",
            nested_alias.as_str(),
            "route-b",
            "route-b",
            "a",
            nested_model.as_str(),
        ),
    ];
    let count = cases.len();
    let upstream_task = tokio::spawn(async move {
        let mut captured = Vec::new();
        for _ in 0..count {
            let (mut stream, _) = upstream.accept().await.unwrap();
            let request = read_http_request(&mut stream).await.unwrap();
            write_json_response(&mut stream, 200, &json!({"created":1,"data":[]}))
                .await
                .unwrap();
            captured.push(request);
        }
        captured
    });
    let router = LocalRouter::start_with_logger(
        &config,
        Arc::new(RouteRequestLogController::with_root(
            logs.path().to_path_buf(),
        )),
    )
    .await
    .unwrap();
    let endpoint = router.endpoint();
    let client = test_http_client_builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    for (index, (path, requested, header_hint, body_hint, _, _)) in cases.iter().enumerate() {
        let response = client
            .post(format!("{}/images/{path}", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .header("thread-id", format!("image-alias-{index}"))
            .header(
                TURN_METADATA_HEADER,
                json!({ROUTE_METADATA_KEY:header_hint,"keep":"header"}).to_string(),
            )
            .json(&json!({
                "model":requested, "prompt":"draw an otter",
                "client_metadata":{ROUTE_METADATA_KEY:body_hint,"keep":"body"}
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK, "case {index}");
        response.bytes().await.unwrap();
    }
    let captured = tokio::time::timeout(Duration::from_secs(5), upstream_task)
        .await
        .unwrap()
        .unwrap();
    router.stop().await.unwrap();
    let page = crate::route_request_log::query_route_request_logs(
        logs.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery::default(),
    )
    .unwrap();
    assert_eq!(page.total, count as u64);
    for (index, ((path, requested, _, _, route, expected_model), request)) in
        cases.into_iter().zip(captured).enumerate()
    {
        assert_eq!(
            request.path,
            format!("/{route}/v1/images/{path}"),
            "case {index}"
        );
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["model"], expected_model, "case {index}");
        assert_eq!(body["prompt"], "draw an otter");
        assert!(body["client_metadata"].get(ROUTE_METADATA_KEY).is_none());
        assert_eq!(body["client_metadata"]["keep"], "body");
        assert!(incoming_header(&request, TURN_METADATA_HEADER).is_none());
        let session = format!("image-alias-{index}");
        let item = page
            .items
            .iter()
            .find(|item| item.codex_session_id.as_deref() == Some(session.as_str()))
            .unwrap();
        assert_eq!(item.requested_model, requested);
        assert_eq!(item.model.as_deref(), Some(expected_model));
        assert_eq!(
            item.provider.as_deref(),
            Some(if route == "a" {
                provider_a.as_str()
            } else {
                "route-b"
            })
        );
        assert_eq!(item.status, "succeeded");
    }
}

#[tokio::test]
async fn router_proxies_image_generation_to_the_default_openai_route() {
    let logs = tempfile::tempdir().unwrap();
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let authorization = incoming_header(&request, "authorization").map(str::to_string);
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        let response = r#"{"created":1,"data":[{"b64_json":"aGVsbG8="}]}"#;
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nx-codex-turn-state: sticky-token\r\nset-cookie: session=private-value\r\nconnection: close\r\n\r\n{response}",
                    response.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        (request.path, authorization, body)
    });
    let (mut config, provider_id, model) =
        router_config(format!("http://{upstream_address}/v1/responses"));
    config.default_model = model_alias(&provider_id, &model);
    config.route_request_log.enabled = true;
    config.route_request_log.backend = RouteRequestLogBackend::Sqlite;
    config.route_request_log.batch_size = 1;
    let router = LocalRouter::start_with_logger(
        &config,
        Arc::new(RouteRequestLogController::with_root(
            logs.path().to_path_buf(),
        )),
    )
    .await
    .unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/images/generations", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({"model":"gpt-image-2","prompt":"draw an otter"}))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(response.json::<Value>().await.unwrap()["created"], 1);
    let (path, authorization, body) = upstream_task.await.unwrap();
    assert_eq!(path, "/v1/images/generations");
    assert_eq!(authorization.as_deref(), Some("Bearer sk-upstream"));
    assert_eq!(body["model"], "gpt-image-2");
    assert_eq!(body["prompt"], "draw an otter");
    let invalid = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .body("not-json")
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), reqwest::StatusCode::BAD_REQUEST);
    let deadline = Instant::now() + Duration::from_secs(5);
    while router.request_log_health().await.stats.entries_written < 2 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // 统计查询默认按 `timestamp_unix_ms < now_ms` 过滤，推进 2ms 避免同毫秒写入尚未落入半开区间。
    tokio::time::sleep(Duration::from_millis(2)).await;
    let stats = test_http_client()
        .post(format!(
            "{}/codey/api/query_route_request_log_stats",
            endpoint.base_url.trim_end_matches("/v1")
        ))
        .header(ROUTER_AUTH_HEADER, &endpoint.token)
        .json(&json!({"groupBy":"request_kind"}))
        .send()
        .await
        .unwrap();
    assert_eq!(stats.status(), reqwest::StatusCode::OK);
    let stats = stats.json::<Value>().await.unwrap();
    assert_eq!(stats["total"], 2);
    assert_eq!(stats["succeededCount"], 1);
    assert_eq!(stats["failedCount"], 1);
    assert_eq!(stats["recordingHealth"]["entriesWritten"], 2);
    router.stop().await.unwrap();
    let page = crate::route_request_log::query_route_request_logs(
        logs.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery::default(),
    )
    .unwrap();
    assert_eq!(page.total, 2);
    let image = page
        .items
        .iter()
        .find(|item| item.request_kind == "images_generations")
        .unwrap();
    assert_eq!(image.status, "succeeded");
    assert_eq!(image.model.as_deref(), Some("gpt-image-2"));
    assert_eq!(image.total_tokens, None);
    // HTTP 上游路径要同时记录请求头与响应头，凭据和粘性路由令牌均脱敏。
    let request_headers = image.upstream_request_headers.as_deref().unwrap();
    assert!(request_headers.contains("authorization: [REDACTED]"));
    assert!(request_headers.contains("content-type: application/json"));
    let response_headers = image.upstream_response_headers.as_deref().unwrap();
    assert!(
        response_headers.contains("x-codex-turn-state: [REDACTED]"),
        "recorded response headers: {response_headers}"
    );
    assert!(!response_headers.contains("sticky-token"));
    assert!(response_headers.contains("set-cookie: [REDACTED]"));
    let rejected = page
        .items
        .iter()
        .find(|item| item.request_kind == "responses")
        .unwrap();
    assert_eq!(rejected.status, "failed");
    assert_eq!(rejected.error_code.as_deref(), Some("invalid_request_body"));
}

#[tokio::test]
async fn router_rejects_unknown_raw_models_instead_of_guessing_a_route() {
    let (config, _, _) = router_config("http://127.0.0.1:9/v1".to_string());
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({"model":"unknown-model","input":"hello"}))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
    let body = response.json::<Value>().await.unwrap();
    assert_eq!(body["error"]["code"], "model_not_enabled");
    router.stop().await.unwrap();
}

#[tokio::test]
async fn request_log_preserves_subagent_source_before_route_resolution() {
    for backend in [
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogBackend::Ndjson,
    ] {
        let logs = tempfile::tempdir().unwrap();
        let (mut config, _, _) = router_config("http://127.0.0.1:9/v1".to_string());
        config.route_request_log.enabled = true;
        config.route_request_log.backend = backend;
        let router = LocalRouter::start_with_logger(
            &config,
            Arc::new(RouteRequestLogController::with_root(
                logs.path().to_path_buf(),
            )),
        )
        .await
        .unwrap();
        let endpoint = router.endpoint();
        let client = test_http_client();
        for (model, subagent, parent) in [
            ("missing-memory-model", true, None),
            ("missing-worker-model", true, Some("parent-thread")),
            ("missing-main-model", false, None),
        ] {
            let mut request = client
                .post(format!("{}/responses", endpoint.base_url))
                .bearer_auth(&endpoint.token)
                .header("thread-id", "request-thread")
                .json(&json!({"model":model,"reasoning":{"effort":"medium"},"input":"private content"}));
            if subagent {
                request = request.header("x-openai-subagent", "memory_consolidation");
            }
            if let Some(parent) = parent {
                request = request.header("x-codex-parent-thread-id", parent);
            }
            let response = request.send().await.unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
            assert_eq!(
                response.json::<Value>().await.unwrap()["error"]["code"],
                "model_not_enabled"
            );
        }
        let response = client
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .header("x-codex-parent-thread-id", "early-parent")
            .body("invalid json")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
        router.stop().await.unwrap();
        let items: Vec<Value> = match backend {
            RouteRequestLogBackend::Sqlite => {
                let page = crate::route_request_log::query_route_request_logs(
                    logs.path(),
                    backend,
                    RouteRequestLogQuery::default(),
                )
                .unwrap();
                assert!(page.queryable);
                page.items
                    .into_iter()
                    .map(|item| serde_json::to_value(item).unwrap())
                    .collect()
            }
            RouteRequestLogBackend::Ndjson => {
                std::fs::read_to_string(logs.path().join("route-requests.ndjson"))
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect()
            }
        };
        assert_eq!(items.len(), 4, "{backend:?}");
        for item in &items {
            assert!(item["provider"].is_null());
            assert!(item["upstreamTransport"].is_null());
            assert!(item["totalTokens"].is_null());
            assert!(item["tokenUsage"]["totalTokens"].is_null());
            assert_eq!(item["usageReported"], false);
            assert!(!item.to_string().contains("private content"));
            match item["requestedModel"].as_str().unwrap() {
                "missing-memory-model" => {
                    assert_eq!(item["subagent"], true);
                    assert_eq!(item["codexSessionIsParent"], true);
                    assert!(item["codexSessionId"].is_null());
                }
                "missing-worker-model" => {
                    assert_eq!(item["subagent"], true);
                    assert_eq!(item["codexSessionIsParent"], true);
                    assert_eq!(item["codexSessionId"], "parent-thread");
                }
                "missing-main-model" => {
                    assert_eq!(item["subagent"], false);
                    assert_eq!(item["codexSessionIsParent"], false);
                    assert_eq!(item["codexSessionId"], "request-thread");
                }
                "" => {
                    assert_eq!(item["subagent"], true);
                    assert_eq!(item["codexSessionIsParent"], true);
                    assert_eq!(item["codexSessionId"], "early-parent");
                    assert_eq!(item["errorCode"], "invalid_request_body");
                }
                model => panic!("unexpected request model: {model}"),
            }
        }
    }
}

#[tokio::test]
async fn router_rejects_requests_without_the_launch_token() {
    let (config, provider_id, model) = router_config("http://127.0.0.1:9/v1".to_string());
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .json(&json!({"model":model_alias(&provider_id, &model),"input":"hello"}))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
    let body = response.json::<Value>().await.unwrap();
    assert_eq!(body["error"]["code"], "invalid_router_token");

    let gateway_root = endpoint.base_url.trim_end_matches("/v1");
    let legacy_capability_response = test_http_client()
        .post(format!("{gateway_root}/{}/v1/responses", endpoint.token))
        .json(&json!({"model":model_alias(&provider_id, &model),"input":"hello"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        legacy_capability_response.status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    router.stop().await.unwrap();
}

#[tokio::test]
async fn router_rejects_unauthorized_request_before_reading_its_body() {
    let (config, _, _) = router_config("http://127.0.0.1:9/v1".to_string());
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let url = reqwest::Url::parse(&endpoint.base_url).unwrap();
    let mut stream = TcpStream::connect((url.host_str().unwrap(), url.port().unwrap()))
        .await
        .unwrap();
    stream
        .write_all(
            b"POST /v1/responses HTTP/1.1\r\nhost: localhost\r\ncontent-length: 1048576\r\nconnection: close\r\n\r\n",
        )
        .await
        .unwrap();

    let mut response = String::new();
    tokio::time::timeout(Duration::from_secs(1), stream.read_to_string(&mut response))
        .await
        .expect("unauthorized request must not wait for its declared body")
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 401 Unauthorized\r\n"));
    assert!(response.contains("invalid_router_token"));
    router.stop().await.unwrap();
}

#[tokio::test]
async fn request_log_excludes_non_model_paths_but_keeps_rejected_model_requests() {
    let logs = tempfile::tempdir().unwrap();
    let (mut config, _, _) = router_config("http://127.0.0.1:9/v1".to_string());
    config.route_request_log.enabled = true;
    config.route_request_log.backend = RouteRequestLogBackend::Sqlite;
    let router = LocalRouter::start_with_logger(
        &config,
        Arc::new(RouteRequestLogController::with_root(
            logs.path().to_path_buf(),
        )),
    )
    .await
    .unwrap();
    let endpoint = router.endpoint();
    let root = endpoint.base_url.trim_end_matches("/v1");
    let client = test_http_client();

    for path in [
        "/favicon.ico",
        "/apple-touch-icon.png",
        "/robots.txt",
        "/.well-known/appspecific/com.chrome.devtools.json",
        "/",
        "/codey/missing.js",
    ] {
        for authenticated in [false, true] {
            let mut request = client.get(format!("{root}{path}"));
            if authenticated {
                request = request.bearer_auth(&endpoint.token);
            }
            let response = request.send().await.unwrap();
            assert_eq!(
                response.status().as_u16(),
                if authenticated { 404 } else { 401 }
            );
        }
    }
    let model_paths = [
        "/v1/models",
        "/models",
        "/v1/responses",
        "/responses",
        "/v1/images/generations",
        "/images/generations",
        "/v1/responses/compact",
        "/responses/compact",
    ];
    for path in model_paths {
        let response = client.post(format!("{root}{path}")).send().await.unwrap();
        assert_eq!(response.status().as_u16(), 401);
    }
    let response = client
        .get(format!("{root}/v1/responses"))
        .bearer_auth(&endpoint.token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 404);
    router.stop().await.unwrap();
    let page = crate::route_request_log::query_route_request_logs(
        logs.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery::default(),
    )
    .unwrap();
    assert_eq!(page.total, (model_paths.len() + 1) as u64);
    assert_eq!(
        page.items
            .iter()
            .filter(|entry| entry.error_code.as_deref() == Some("invalid_router_token"))
            .count(),
        model_paths.len()
    );
    assert_eq!(
        page.items
            .iter()
            .filter(|entry| entry.error_code.as_deref() == Some("not_found"))
            .count(),
        1
    );
}

#[tokio::test]
async fn request_log_query_api_returns_400_with_field_reason_for_invalid_usage() {
    let (config, _, _) = router_config("http://127.0.0.1:9/v1".to_string());
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let gateway_root = endpoint.base_url.trim_end_matches("/v1");
    let client = test_http_client();

    for path in [
        "/codey/api/query_route_request_logs",
        "/codey/api/query_route_request_log_stats",
    ] {
        let cases = [
            (
                json!({"protocol": "ftp"}),
                vec!["http_sse", "ws", "invalid_request_log_query"],
            ),
            (
                json!({"status": "ok"}),
                vec!["succeeded", "failed", "invalid_request_log_query"],
            ),
            (
                json!({"groupby": "model"}),
                vec!["groupBy", "unknown field"],
            ),
            (json!({"pageSize": 0}), vec!["pageSize"]),
            (json!({"page": 0}), vec!["page"]),
            (
                json!({"fromUnixMs": 10_000, "toUnixMs": 5_000, "cursorMode": true}),
                vec!["fromUnixMs", "toUnixMs"],
            ),
        ];
        for (body, needles) in &cases {
            let response = client
                .post(format!("{gateway_root}{path}"))
                .header(ROUTER_AUTH_HEADER, &endpoint.token)
                .json(body)
                .send()
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                reqwest::StatusCode::BAD_REQUEST,
                "{path} {body}"
            );
            let text = response.text().await.unwrap();
            for needle in needles {
                assert!(
                    text.contains(needle),
                    "{path} {body} -> {text} missing {needle}"
                );
            }
        }
    }

    // 端点误用型语义错误同样必须在第一步 400 暴露，而不是 500。
    let endpoint_misuse = [
        (
            "/codey/api/query_route_request_logs",
            json!({"groupSort": "tokens"}),
            "groupSort",
        ),
        (
            "/codey/api/query_route_request_log_stats",
            json!({"allTime": true, "fromUnixMs": 1, "toUnixMs": 2}),
            "allTime",
        ),
        (
            "/codey/api/query_route_request_log_models",
            json!({"afterModel": "x".repeat(4097)}),
            "afterModel",
        ),
        (
            "/codey/api/query_route_request_log_models",
            json!({"fromUnixMs": 500, "toUnixMs": 100}),
            "fromUnixMs",
        ),
    ];
    for (path, body, needle) in endpoint_misuse {
        let response = client
            .post(format!("{gateway_root}{path}"))
            .header(ROUTER_AUTH_HEADER, &endpoint.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "{path} {body}"
        );
        let text = response.text().await.unwrap();
        assert!(text.contains("invalid_request_log_query"), "{text}");
        assert!(text.contains(needle), "{text} missing {needle}");
    }
    router.stop().await.unwrap();
}

#[tokio::test]
async fn request_log_page_is_public_but_its_api_requires_the_launch_token() {
    let (config, provider_id, model) = router_config("http://127.0.0.1:9/v1".to_string());
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let gateway_root = endpoint.base_url.trim_end_matches("/v1");
    let client = test_http_client();

    let page = client
        .get(format!("{gateway_root}{REQUEST_LOG_PAGE_PATH}"))
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), reqwest::StatusCode::OK);
    assert!(page.text().await.unwrap().contains(REQUEST_LOG_SCRIPT_PATH));
    let script = client
        .get(format!("{gateway_root}{REQUEST_LOG_SCRIPT_PATH}"))
        .send()
        .await
        .unwrap();
    assert_eq!(script.status(), reqwest::StatusCode::OK);
    let script_text = script.text().await.unwrap();
    assert!(script_text.contains("codey-request-log-token"));
    assert!(script_text.contains("/codey/api/"));
    assert!(!script_text.contains("codey-overlay-modal-container"));
    assert_eq!(
        endpoint.request_log_url(None),
        format!("{gateway_root}{REQUEST_LOG_PAGE_PATH}#{}", endpoint.token)
    );
    for theme in ["light", "dark"] {
        assert_eq!(
            endpoint.request_log_url(Some(theme)),
            format!(
                "{gateway_root}{REQUEST_LOG_PAGE_PATH}?theme={theme}#{}",
                endpoint.token
            )
        );
    }
    assert_eq!(
        endpoint.request_log_url(Some("dark#untrusted")),
        endpoint.request_log_url(None)
    );

    for command in [
        "load_codey_config",
        "query_route_request_logs",
        "query_route_request_log_stats",
        "query_route_request_log_models",
        "query_official_account_usage",
        "list_official_accounts",
    ] {
        let unauthorized = client
            .post(format!("{gateway_root}/codey/api/{command}"))
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), reqwest::StatusCode::UNAUTHORIZED);
    }

    let catalog = client
        .post(format!("{gateway_root}/codey/api/load_codey_config"))
        .header(ROUTER_AUTH_HEADER, &endpoint.token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(catalog.status(), reqwest::StatusCode::OK);
    let catalog = catalog.json::<Value>().await.unwrap();
    assert_eq!(catalog["config"]["profiles"][0]["id"], "route-a");
    assert_eq!(
        catalog["config"]["selectedModelsByProvider"][&provider_id][0],
        model
    );
    assert!(catalog["config"]["profiles"][0].get("apiKey").is_none());
    assert!(catalog["config"]["profiles"][0].get("baseUrl").is_none());

    let candidates = client
        .post(format!(
            "{gateway_root}/codey/api/query_route_request_log_models"
        ))
        .header(ROUTER_AUTH_HEADER, &endpoint.token)
        .json(&json!({"fromUnixMs": 1, "toUnixMs": 2000}))
        .send()
        .await
        .unwrap();
    assert_eq!(candidates.status(), reqwest::StatusCode::OK);
    let candidates = candidates.json::<Value>().await.unwrap();
    assert!(candidates["models"].is_array());
    assert!(candidates["queryable"].is_boolean());
    assert!(candidates["nextCursor"].is_null());

    let invalid_candidates = client
        .post(format!(
            "{gateway_root}/codey/api/query_route_request_log_models"
        ))
        .header(ROUTER_AUTH_HEADER, &endpoint.token)
        .json(&json!({"unrecognizedField": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        invalid_candidates.status(),
        reqwest::StatusCode::BAD_REQUEST
    );

    let usage = client
        .post(format!(
            "{gateway_root}/codey/api/query_official_account_usage"
        ))
        .header(ROUTER_AUTH_HEADER, &endpoint.token)
        .json(&json!({"forceRefresh": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(usage.status(), reqwest::StatusCode::OK);
    assert_eq!(
        usage.json::<Value>().await.unwrap()["status"],
        "unavailable"
    );
    let invalid_usage = client
        .post(format!(
            "{gateway_root}/codey/api/query_official_account_usage"
        ))
        .header(ROUTER_AUTH_HEADER, &endpoint.token)
        .json(&json!({"forceRefresh": "yes"}))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid_usage.status(), reqwest::StatusCode::BAD_REQUEST);
    let invalid_usage = invalid_usage.json::<Value>().await.unwrap();
    assert!(
        invalid_usage["error"]["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("额度查询参数无效"))
    );

    // 系统浏览器里的请求日志页通过本地路由获取账号目录，用于账号筛选和账号名显示。
    let accounts = client
        .post(format!("{gateway_root}/codey/api/list_official_accounts"))
        .header(ROUTER_AUTH_HEADER, &endpoint.token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(accounts.status(), reqwest::StatusCode::OK);
    let accounts = accounts.json::<Value>().await.unwrap();
    assert_eq!(accounts["status"], "ok");
    assert!(accounts["accounts"].is_array());

    router.stop().await.unwrap();
}

#[test]
fn reason_phrase_uses_canonical_text_for_every_status() {
    assert_eq!(reason_phrase(200), "OK");
    assert_eq!(reason_phrase(401), "Unauthorized");
    assert_eq!(reason_phrase(424), "Failed Dependency");
    // Statuses that the old fixed table lacked no longer fall back to "OK".
    assert_eq!(reason_phrase(403), "Forbidden");
    assert_eq!(reason_phrase(413), "Payload Too Large");
    assert_eq!(reason_phrase(429), "Too Many Requests");
    assert_eq!(reason_phrase(529), "Unknown");
}

#[tokio::test]
async fn text_error_response_status_line_carries_matching_reason() {
    let (mut client, mut server) = tokio::io::duplex(4096);
    write_text_error_response(&mut server, 429, "upstream_http_error", "限流")
        .await
        .unwrap();
    drop(server);
    let mut raw = Vec::new();
    client.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8(raw).unwrap();
    assert!(
        text.starts_with("HTTP/1.1 429 Too Many Requests\r\n"),
        "unexpected status line: {text}"
    );
    assert!(text.contains("限流（错误码：upstream_http_error）"));
}

#[tokio::test]
async fn request_body_read_reserves_declared_length_once() {
    let (mut client, mut server) = tokio::io::duplex(64 * 1024);
    let body = vec![b'x'; 40_000];
    let head = format!(
        "POST /v1/responses HTTP/1.1\r\ncontent-length: {}\r\n\r\n",
        body.len()
    );
    let writer = async move {
        client.write_all(head.as_bytes()).await.unwrap();
        for chunk in body.chunks(1_000) {
            client.write_all(chunk).await.unwrap();
        }
        drop(client);
    };
    let reader = async {
        let pending = read_http_request_head(&mut server).await.unwrap();
        read_http_request_body_with_budget(&mut server, pending, None)
            .await
            .unwrap()
    };
    let (_, request) = tokio::join!(writer, reader);
    assert_eq!(request.body.len(), 40_000);
    assert!(
        request.body.capacity() < 40_000 + 8192,
        "capacity {} suggests repeated doubling",
        request.body.capacity()
    );
}

#[tokio::test]
async fn anthropic_stream_authentication_error_is_terminal_and_preserves_details() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let request = read_http_request(&mut stream).await.unwrap();
        let body = r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key sk-upstream"}}"#;
        stream
            .write_all(
                format!(
                    "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\nrequest-id: req_anthropic_1\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        request.path
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model": model_alias(&provider_id, &model),
            "input":"hello",
            "stream":true
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert!(
        response
            .headers()
            .get(CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let body = response.text().await.unwrap();
    assert!(body.contains("线路「Relay」"), "{body}");
    assert!(body.contains("HTTP 401"), "{body}");
    assert!(body.contains("authentication_error"), "{body}");
    assert!(body.contains("invalid x-api-key ***"), "{body}");
    assert!(body.contains("上游请求 ID：req_anthropic_1"), "{body}");
    assert!(!body.contains("sk-upstream"), "{body}");
    let events = parse_responses_websocket_sse_events(&body).unwrap();
    assert_eq!(events[0]["response"]["error"]["code"], "invalid_prompt");
    assert_eq!(events[0]["response"]["error"]["codey"]["httpStatus"], 401);
    assert_eq!(upstream_task.await.unwrap(), "/v1/messages");
    router.stop().await.unwrap();
}

#[tokio::test]
async fn chat_stream_merges_legacy_function_call_deltas_into_indexed_tool_calls() {
    // 上游把同一次调用的两种形状拆开发送：索引式增量给调用 ID，legacy 增量补名字和参数。
    // 两者必须落在同一次调用上，收尾时不能留下没有名字的工具状态。
    let chunks = [
        json!({"choices":[{"index":0,"delta":{"tool_calls":[
            {"index":0,"id":"call-mixed","type":"function","function":{"arguments":""}}
        ]}}]}),
        json!({"choices":[{"index":0,"delta":{
            "function_call":{"name":"lookup","arguments":"{\"q\":1}"}
        }}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
    ];
    let mut sse = chunks
        .iter()
        .map(|chunk| format!("data: {chunk}\n\n"))
        .collect::<String>();
    sse.push_str("data: [DONE]\n\n");

    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_sse = sse.clone();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        read_http_request(&mut stream).await.unwrap();
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{upstream_sse}",
                    upstream_sse.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model": model_alias(&provider_id, &model),
            "input": "hello",
            "stream": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body = response.text().await.unwrap();

    assert!(!body.contains("upstream_stream_error"), "{body}");
    assert!(
        body.contains("response.function_call_arguments.done"),
        "{body}"
    );
    assert!(body.contains("\"call_id\":\"call-mixed\""), "{body}");
    assert!(body.contains("response.completed"), "{body}");
    assert_eq!(upstream_task.await.unwrap(), ());
    router.stop().await.unwrap();
}

#[tokio::test]
async fn chat_stream_merges_reversed_legacy_deltas_and_drops_empty_tool_slots() {
    // 同一调用也可能先给名字后给参数，另外上游还会发完全没有内容的槽位。
    let chunks = [
        json!({"choices":[{"index":0,"delta":{"tool_calls":[
            {"index":0,"id":"call-reversed","type":"function","function":{"name":"look"}}
        ]}}]}),
        json!({"choices":[{"index":0,"delta":{
            "function_call":{"arguments":"{\"q\":2}"}
        }}]}),
        json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":7}]}}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
    ];
    let mut sse = chunks
        .iter()
        .map(|chunk| format!("data: {chunk}\n\n"))
        .collect::<String>();
    sse.push_str("data: [DONE]\n\n");

    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_sse = sse.clone();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        read_http_request(&mut stream).await.unwrap();
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{upstream_sse}",
                    upstream_sse.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model": model_alias(&provider_id, &model),
            "input": "hello",
            "stream": true
        }))
        .send()
        .await
        .unwrap();
    let body = response.text().await.unwrap();

    assert!(!body.contains("upstream_stream_error"), "{body}");
    let parsed = body
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    let items = parsed
        .iter()
        .filter(|event| event["type"] == "response.output_item.done")
        .map(|event| event["item"].clone())
        .collect::<Vec<_>>();
    assert_eq!(items.len(), 1, "{body}");
    assert_eq!(items[0]["name"], "look");
    assert_eq!(items[0]["call_id"], "call-reversed");
    assert_eq!(items[0]["arguments"], "{\"q\":2}");
    assert!(body.contains("response.completed"), "{body}");
    assert_eq!(upstream_task.await.unwrap(), ());
    router.stop().await.unwrap();
}

#[tokio::test]
async fn chat_stream_without_any_tool_name_still_fails_the_route() {
    // 丢弃空槽位不能变成丢弃真实调用：只有参数、始终没有名字的工具仍然是故障。
    let chunks = [
        json!({"choices":[{"index":0,"delta":{"tool_calls":[
            {"index":0,"id":"call-nameless","type":"function","function":{"arguments":"{\"q\":1}"}}
        ]}}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
    ];
    let mut sse = chunks
        .iter()
        .map(|chunk| format!("data: {chunk}\n\n"))
        .collect::<String>();
    sse.push_str("data: [DONE]\n\n");

    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_sse = sse.clone();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        read_http_request(&mut stream).await.unwrap();
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{upstream_sse}",
                    upstream_sse.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model": model_alias(&provider_id, &model),
            "input": "hello",
            "stream": true
        }))
        .send()
        .await
        .unwrap();
    let body = response.text().await.unwrap();

    assert!(body.contains("upstream_stream_error"), "{body}");
    assert!(body.contains("response.failed"), "{body}");
    assert!(
        body.contains("线路「Relay」返回了无法继续处理的流式响应"),
        "{body}"
    );
    assert_eq!(upstream_task.await.unwrap(), ());
    router.stop().await.unwrap();
}

/// 跑一条 chat SSE 流，返回下游收到的全部 Responses 事件。
async fn collect_responses_events_from_chat_stream(chunks: &[Value]) -> Vec<Value> {
    let mut sse = chunks
        .iter()
        .map(|chunk| format!("data: {chunk}\n\n"))
        .collect::<String>();
    sse.push_str("data: [DONE]\n\n");

    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        read_http_request(&mut stream).await.unwrap();
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                    sse.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    let (mut config, provider_id, model) = router_config(format!("http://{upstream_address}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();

    let response = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model": model_alias(&provider_id, &model),
            "input": "hello",
            "stream": true
        }))
        .send()
        .await
        .unwrap();
    let body = response.text().await.unwrap();
    let events = body
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    upstream_task.await.unwrap();
    router.stop().await.unwrap();
    events
}

fn response_output(events: &[Value]) -> Vec<Value> {
    events
        .iter()
        .find(|event| event["type"] == "response.completed")
        .map(|event| {
            event["response"]["output"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn chat_stream_keeps_output_index_contiguous_after_dropping_empty_slots() {
    // 空槽位如果先出现，会占用 output_index；它被丢弃后剩下的工具项必须从 0 开始编号。
    let events = collect_responses_events_from_chat_stream(&[
        json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":9}]}}]}),
        json!({"choices":[{"index":0,"delta":{"tool_calls":[
            {"index":0,"id":"call-real","type":"function","function":{"name":"lookup","arguments":"{}"}}
        ]}}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
    ])
    .await;

    let added = events
        .iter()
        .filter(|event| event["type"] == "response.output_item.added")
        .map(|event| event["output_index"].as_u64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(added, vec![0], "{events:#?}");
    let output = response_output(&events);
    assert_eq!(output.len(), 1, "{output:#?}");
    assert_eq!(output[0]["name"], "lookup");
}

#[tokio::test]
async fn chat_stream_keeps_distinct_tools_separate_across_both_shapes() {
    // 上游同时用 legacy 与索引式形状表达两个不同工具时，两种到达顺序下都不能被拼成一个。
    let legacy_first = json!([
        {"choices":[{"index":0,"delta":{"function_call":{"name":"alpha","arguments":"{\"a\":1}"}}}]},
        {"choices":[{"index":0,"delta":{"tool_calls":[
            {"index":0,"id":"call-beta","type":"function","function":{"name":"beta","arguments":"{\"b\":2}"}}
        ]}}]},
        {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]},
    ]);
    let indexed_first = json!([
        {"choices":[{"index":0,"delta":{"tool_calls":[
            {"index":0,"id":"call-beta","type":"function","function":{"name":"beta","arguments":"{\"b\":2}"}}
        ]}}]},
        {"choices":[{"index":0,"delta":{"function_call":{"name":"alpha","arguments":"{\"a\":1}"}}}]},
        {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]},
    ]);

    for chunks in [legacy_first, indexed_first] {
        let chunks = chunks.as_array().unwrap().clone();
        let events = collect_responses_events_from_chat_stream(&chunks).await;
        let output = response_output(&events);
        let mut names = output
            .iter()
            .map(|item| item["name"].as_str().unwrap_or_default().to_string())
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(names, vec!["alpha", "beta"], "{output:#?}");
    }
}

#[tokio::test]
async fn router_listener_binds_loopback_and_never_repeats_live_ports() {
    // 绑定成功即独占端口，所以并发/连续启动不会把同一个端口分配两次。
    let mut listeners: Vec<TcpListener> = Vec::new();
    for _ in 0..16 {
        let listener = bind_router_listener().await.unwrap();
        let address = listener.local_addr().unwrap();
        assert_eq!(address.ip(), std::net::Ipv4Addr::LOCALHOST);
        let port = address.port();
        assert_ne!(port, 0);
        for existing in &listeners {
            assert_ne!(
                existing.local_addr().unwrap().port(),
                port,
                "端口 {port} 被重复分配"
            );
        }
        listeners.push(listener);
    }
}

#[tokio::test]
async fn an_occupied_candidate_port_is_skipped() {
    // 模拟首选端口被占用，确认探测顺序向上，不依赖本机端口状态。
    let mut attempted = Vec::new();
    let port = bind_router_listener_with(|address| {
        attempted.push(address.port());
        std::future::ready(if address.port() == ROUTER_PORT_START {
            Err(std::io::Error::from(std::io::ErrorKind::AddrInUse))
        } else {
            Ok(address.port())
        })
    })
    .await
    .unwrap();
    assert_eq!(port, ROUTER_PORT_START + 1);
    assert_eq!(attempted, vec![ROUTER_PORT_START, ROUTER_PORT_START + 1]);
}

#[tokio::test]
async fn router_listener_prefers_the_fixed_port() {
    let mut attempted = Vec::new();
    let port = bind_router_listener_with(|address| {
        assert_eq!(*address.ip(), std::net::Ipv4Addr::LOCALHOST);
        attempted.push(address.port());
        std::future::ready(Ok(address.port()))
    })
    .await
    .unwrap();
    assert_eq!(port, ROUTER_PORT_START);
    assert_eq!(attempted, vec![ROUTER_PORT_START]);
}

#[tokio::test]
async fn router_listener_falls_back_after_all_candidates_fail() {
    for kind in [
        std::io::ErrorKind::AddrInUse,
        std::io::ErrorKind::PermissionDenied,
    ] {
        let mut attempted = Vec::new();
        let port = bind_router_listener_with(|address| {
            assert_eq!(*address.ip(), std::net::Ipv4Addr::LOCALHOST);
            attempted.push(address.port());
            std::future::ready(if address.port() == 0 {
                Ok(59_775)
            } else {
                Err(std::io::Error::from(kind))
            })
        })
        .await
        .unwrap();
        assert_eq!(port, 59_775);
        let expected: Vec<_> = (ROUTER_PORT_START..ROUTER_PORT_START + ROUTER_PORT_PROBES)
            .chain(std::iter::once(0))
            .collect();
        assert_eq!(attempted, expected);
    }
}

#[test]
fn router_token_persists_across_router_starts() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("router-token");

    let first = load_or_create_router_token_at(&path);
    assert!(first.starts_with("codey-router-"));
    // 重启再次读取时沿用同一个令牌，旧日志页面刷新后仍能通过鉴权。
    assert_eq!(load_or_create_router_token_at(&path), first);
    // 内容损坏时生成并写回新令牌，不阻塞路由启动。
    std::fs::write(&path, b"garbage").unwrap();
    let regenerated = load_or_create_router_token_at(&path);
    assert!(regenerated.starts_with("codey-router-"));
    assert_ne!(regenerated, first);
    assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), regenerated);
}

#[tokio::test]
async fn router_listener_reports_kernel_allocation_failure() {
    let mut attempts = 0;
    let error = bind_router_listener_with::<u16, _, _>(|address| {
        attempts += 1;
        std::future::ready(Err(std::io::Error::from(if address.port() == 0 {
            std::io::ErrorKind::PermissionDenied
        } else {
            std::io::ErrorKind::AddrInUse
        })))
    })
    .await
    .unwrap_err();
    assert_eq!(attempts, usize::from(ROUTER_PORT_PROBES) + 1);
    assert_eq!(error.to_string(), "启动 Codey 本地路由失败");
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::PermissionDenied
    );
}

#[tokio::test]
async fn chat_url_citations_are_flattened_and_malformed_entries_filtered_across_modes() {
    let annotations = json!([
        {
            "type": "url_citation",
            "url_citation": {
                "url": "https://openai.com/news",
                "title": "OpenAI News",
                "start_index": 0,
                "end_index": 6
            }
        },
        {
            "type": "url_citation",
            "url": "https://rust-lang.org/",
            "start_index": 7,
            "end_index": 11
        },
        {
            "type": "url_citation",
            "url_citation": {"url": "", "title": "empty", "start_index": 0, "end_index": 1}
        },
        {
            "type": "url_citation",
            "url_citation": {"url": "https://bad.example/", "start_index": "0", "end_index": 2}
        },
        {
            "type": "url_citation",
            "url_citation": {"url": "https://missing-end.example/", "start_index": 0}
        }
    ]);
    let expected = json!([
        {
            "type": "url_citation",
            "url": "https://openai.com/news",
            "title": "OpenAI News",
            "start_index": 0,
            "end_index": 6
        },
        {
            "type": "url_citation",
            "url": "https://rust-lang.org/",
            "title": "",
            "start_index": 7,
            "end_index": 11
        }
    ]);

    // 1. 非流式 JSON 转换
    let body = chat_completion_to_responses_body(
        json!({
            "id": "chatcmpl-cite",
            "created": 1,
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "OpenAI Rust",
                    "annotations": annotations
                },
                "finish_reason": "stop"
            }]
        }),
        "gpt-5-search",
    )
    .unwrap();
    assert_eq!(body["output"][0]["content"][0]["annotations"], expected);

    // 2. 缓冲 SSE 与实时流式 SSE 转换
    let sse = format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"id":"chatcmpl-cite","choices":[{"index":0,"delta":{"role":"assistant","content":"OpenAI Rust"},"finish_reason":null}]}),
        json!({"id":"chatcmpl-cite","choices":[{"index":0,"delta":{"annotations":annotations},"finish_reason":"stop"}]})
    );
    let collected_chat = parse_chat_completion_sse_bytes(sse.as_bytes(), "gpt-5-search").unwrap();
    let collected_resp = chat_completion_to_responses_body(collected_chat, "gpt-5-search").unwrap();
    assert_eq!(
        collected_resp["output"][0]["content"][0]["annotations"],
        expected
    );

    let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = upstream.local_addr().unwrap();
    let sse_payload = sse.clone();
    let upstream_task = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let _ = read_http_request(&mut stream).await.unwrap();
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse_payload}",
                    sse_payload.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    let (mut config, provider, model) = router_config(format!("http://{addr}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let stream_text = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({"model": model_alias(&provider, &model), "input": "cite", "stream": true}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let events = parse_responses_websocket_sse_events(&stream_text).unwrap();
    let completed = events
        .iter()
        .find(|event| event["type"] == "response.completed")
        .unwrap();
    assert_eq!(
        completed["response"]["output"][0]["content"][0]["annotations"],
        expected
    );
    upstream_task.await.unwrap();
    router.stop().await.unwrap();
}

#[tokio::test]
async fn terminalless_empty_chat_sse_is_rejected_while_legitimate_empty_stop_succeeds() {
    // 异常空流（无 finish_reason 且无任何输出，包括空 EOF 与仅发 [DONE]）必须报错，不伪造空 completed。
    for bad_sse in [
        "",
        ": keepalive\n\n",
        "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"},\"finish_reason\":null}]}\n\n",
        "data: [DONE]\n\n",
        "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"},\"finish_reason\":null}]}\n\ndata: [DONE]\n\n",
    ] {
        assert!(
            parse_chat_completion_sse_bytes(bad_sse.as_bytes(), "m").is_err(),
            "buffered SSE should reject: {bad_sse:?}"
        );

        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = upstream.local_addr().unwrap();
        let payload = bad_sse.to_string();
        let upstream_task = tokio::spawn(async move {
            let (mut stream, _) = upstream.accept().await.unwrap();
            let _ = read_http_request(&mut stream).await.unwrap();
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                        payload.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });
        let (mut config, provider, model) = router_config(format!("http://{addr}/v1"));
        config.profiles[0].upstream_protocol =
            crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
        config.profiles[0].normalize();
        let router = LocalRouter::start(&config).await.unwrap();
        let endpoint = router.endpoint();
        let text = test_http_client()
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .json(&json!({"model": model_alias(&provider, &model), "input": "hi", "stream": true}))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let events = parse_responses_websocket_sse_events(&text).unwrap();
        assert!(
            events
                .iter()
                .any(|event| event["type"] == "response.failed"),
            "streaming SSE must emit response.failed for {bad_sse:?}, got {events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|event| event["type"] == "response.completed"),
            "streaming SSE must not emit response.completed for {bad_sse:?}"
        );
        upstream_task.await.unwrap();
        router.stop().await.unwrap();
    }

    // 合法空回复（带有明确 finish_reason="stop"）保持兼容。
    let valid_empty = "data: {\"id\":\"c-ok\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let parsed = parse_chat_completion_sse_bytes(valid_empty.as_bytes(), "m").unwrap();
    let converted = chat_completion_to_responses_body(parsed, "m").unwrap();
    assert_eq!(converted["status"], "completed");
    assert_eq!(converted["output"][0]["content"][0]["text"], "");
}

#[tokio::test]
async fn anthropic_incomplete_reason_maps_truncation_and_refusal_on_json_and_sse() {
    for (stop_reason, expected_reason) in [
        (Some("max_tokens"), Some("max_output_tokens")),
        (
            Some("model_context_window_exceeded"),
            Some("max_output_tokens"),
        ),
        (Some("pause_turn"), Some("max_output_tokens")),
        (Some("refusal"), Some("content_filter")),
        (Some("end_turn"), None),
        (Some("tool_use"), None),
        (None, None),
    ] {
        assert_eq!(anthropic_incomplete_reason(stop_reason), expected_reason);
        let json_msg = json!({
            "id":"msg_inc",
            "type":"message",
            "role":"assistant",
            "model":"claude-test",
            "content":[{"type":"text","text":"partial"}],
            "stop_reason":stop_reason,
            "usage":{"input_tokens":5,"output_tokens":3}
        });
        let converted = anthropic_message_to_responses_body(&json_msg, "fallback").unwrap();
        assert_eq!(
            converted["status"],
            if expected_reason.is_some() {
                "incomplete"
            } else {
                "completed"
            }
        );
        assert_eq!(
            converted["incomplete_details"],
            expected_reason
                .map(|reason| json!({"reason":reason}))
                .unwrap_or(Value::Null)
        );

        let sse_stop = stop_reason.unwrap_or("end_turn");
        let expected_sse_reason = anthropic_incomplete_reason(Some(sse_stop));
        let sse = format!(
            concat!(
                "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"msg_sse\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-test\",\"content\":[],\"usage\":{{\"input_tokens\":5}}}}}}\n\n",
                "event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"text\",\"text\":\"\"}}}}\n\n",
                "event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"partial\"}}}}\n\n",
                "event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"{sse_stop}\"}},\"usage\":{{\"output_tokens\":3}}}}\n\n",
                "event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
            ),
            sse_stop = sse_stop
        );
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut socket).await.unwrap();
            write_static_response(&mut socket, "text/event-stream", sse.as_bytes())
                .await
                .unwrap();
        });
        let (mut config, provider, model) = router_config(format!("http://{addr}/v1"));
        config.profiles[0].upstream_protocol =
            crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES.into();
        config.profiles[0].normalize();
        let router = LocalRouter::start(&config).await.unwrap();
        let endpoint = router.endpoint();
        let raw_sse = test_http_client()
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .json(&json!({"model": model_alias(&provider, &model), "input": "hi", "stream": true}))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let events = parse_responses_websocket_sse_events(&raw_sse).unwrap();
        let terminal = events.last().unwrap();
        assert_eq!(
            terminal["type"],
            if expected_sse_reason.is_some() {
                "response.incomplete"
            } else {
                "response.completed"
            }
        );
        assert_eq!(
            terminal["response"]["incomplete_details"],
            expected_sse_reason
                .map(|reason| json!({"reason":reason}))
                .unwrap_or(Value::Null)
        );
        upstream_task.await.unwrap();
        router.stop().await.unwrap();
    }
}

#[tokio::test]
async fn chat_explicit_null_tool_fields_match_omission_while_wrong_types_error_across_json_and_sse()
{
    for message in [
        json!({"role":"assistant","content":"ok"}),
        json!({"role":"assistant","content":"ok","tool_calls":null,"function_call":null}),
    ] {
        let converted = chat_completion_to_responses_body(
            json!({
                "id":"chat-null-ok",
                "choices":[{"index":0,"message":message,"finish_reason":"stop"}]
            }),
            "provider-model",
        )
        .unwrap();
        assert_eq!(converted["output_text"], "ok");
        assert_eq!(converted["output"].as_array().unwrap().len(), 1);
    }

    let valid_legacy = chat_completion_to_responses_body(
        json!({
            "id":"chat-legacy-ok",
            "choices":[{
                "index":0,
                "message":{
                    "role":"assistant",
                    "content":null,
                    "tool_calls":null,
                    "function_call":{"name":"lookup","arguments":"{\"q\":1}"}
                },
                "finish_reason":"function_call"
            }]
        }),
        "provider-model",
    )
    .unwrap();
    assert_eq!(valid_legacy["output"][0]["type"], "function_call");
    assert_eq!(valid_legacy["output"][0]["name"], "lookup");

    let stream_null_chunks = vec![
        json!({"id":"c-null","choices":[{"index":0,"delta":{"role":"assistant","content":"ok","tool_calls":null,"function_call":null}}]}),
        json!({"id":"c-null","choices":[{"index":0,"delta":{"tool_calls":null,"function_call":null},"finish_reason":"stop"}]}),
    ];
    let events = collect_responses_events_from_chat_stream(&stream_null_chunks).await;
    let output = response_output(&events);
    assert_eq!(output.len(), 1);
    assert_eq!(output[0]["content"][0]["text"], "ok");

    let sse_text = concat!(
        "data: {\"id\":\"c-null\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\",\"tool_calls\":null,\"function_call\":null}}]}\n\n",
        "data: {\"id\":\"c-null\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":null,\"function_call\":null},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let collected = parse_chat_completion_sse_bytes(sse_text.as_bytes(), "provider-model").unwrap();
    let converted = chat_completion_to_responses_body(collected, "provider-model").unwrap();
    assert_eq!(converted["output_text"], "ok");

    for bad_tool_calls in [json!("bad"), json!(123), json!(true), json!({})] {
        assert!(
            chat_completion_to_responses_body(
                json!({
                    "choices":[{"index":0,"message":{"role":"assistant","tool_calls":bad_tool_calls.clone()},"finish_reason":"stop"}]
                }),
                "provider-model",
            )
            .is_err()
        );
        let mut acc = ChatSseAccumulator::new("provider-model");
        assert!(
            acc.ingest(
                &json!({"choices":[{"index":0,"delta":{"tool_calls":bad_tool_calls.clone()}}]})
            )
            .is_err()
        );
        let tool_bridge = ResponsesToolBridge::default();
        let mut state = ResponsesSseState::new("provider-model", &tool_bridge);
        let mut sink = BufferedTestDownstream::default();
        assert!(
            emit_chat_stream_event(
                &mut ChatSseAccumulator::for_streaming("provider-model"),
                &mut state,
                &mut sink,
                &json!({"choices":[{"index":0,"delta":{"tool_calls":bad_tool_calls}}]}),
            )
            .await
            .is_err()
        );
    }

    for bad_function_call in [json!("bad"), json!(123), json!(true), json!([])] {
        assert!(
            chat_completion_to_responses_body(
                json!({
                    "choices":[{"index":0,"message":{"role":"assistant","function_call":bad_function_call.clone()},"finish_reason":"stop"}]
                }),
                "provider-model",
            )
            .is_err()
        );
        let mut acc = ChatSseAccumulator::new("provider-model");
        assert!(
            acc.ingest(&json!({"choices":[{"index":0,"delta":{"function_call":bad_function_call.clone()}}]}))
                .is_err()
        );
        let tool_bridge = ResponsesToolBridge::default();
        let mut state = ResponsesSseState::new("provider-model", &tool_bridge);
        let mut sink = BufferedTestDownstream::default();
        assert!(
            emit_chat_stream_event(
                &mut ChatSseAccumulator::for_streaming("provider-model"),
                &mut state,
                &mut sink,
                &json!({"choices":[{"index":0,"delta":{"function_call":bad_function_call}}]}),
            )
            .await
            .is_err()
        );
    }
}

#[derive(Default)]
struct BufferedTestDownstream {
    events: Vec<Value>,
}

impl ResponsesDownstream for BufferedTestDownstream {
    async fn write_json(&mut self, _status: u16, _value: &Value) -> Result<()> {
        Ok(())
    }
    async fn start_event_stream(&mut self) -> Result<()> {
        Ok(())
    }
    async fn write_event(&mut self, event: &Value) -> Result<()> {
        self.events.push(event.clone());
        Ok(())
    }
    async fn finish_event_stream(&mut self) -> Result<()> {
        Ok(())
    }
    async fn proxy_response_with_probe(
        &mut self,
        _response: reqwest::Response,
        _probe: Option<&RouteRequestLogProbe>,
    ) -> Result<()> {
        Ok(())
    }
    async fn write_error(
        &mut self,
        _status: u16,
        _code: &str,
        _message: String,
        _route: Option<&RouteTarget>,
    ) -> Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn anthropic_and_responses_sse_preserve_interleaved_text_and_tool_call_ordering() {
    let declared_tools = json!([
        {"type":"function","name":"look","parameters":{"type":"object"}},
        {"type":"function","name":"lookup","parameters":{"type":"object"}},
        {"type":"function","name":"first","parameters":{"type":"object"}},
        {"type":"function","name":"second","parameters":{"type":"object"}},
        {
            "type":"namespace",
            "name":"fs",
            "description":"Filesystem tools",
            "tools":[
                {"type":"function","name":"read","parameters":{"type":"object"}},
                {"type":"function","name":"read_all","parameters":{"type":"object"}}
            ]
        }
    ]);
    let anthropic_converted = responses_to_anthropic_messages_request(&json!({
        "model": "claude-test",
        "input": "hi",
        "tools": declared_tools,
    }))
    .unwrap();
    let ns_read_upstream = anthropic_converted.body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|tool| {
            let name = tool["name"].as_str().unwrap();
            (name.starts_with(NAMESPACE_UPSTREAM_TOOL_PREFIX) && !name.ends_with("read_all"))
                .then(|| name.to_string())
        })
        .unwrap();

    let cases = [
        (
            "interleaved_prefix_tool",
            vec![
                json!({"type":"text","text":"A"}),
                json!({"type":"tool_use","id":"call-1","name":"look","input":{"q":1}}),
                json!({"type":"text","text":"B"}),
            ],
            vec![
                ("message", "A", None),
                ("function_call", "look", None),
                ("message", "B", None),
            ],
            "AB",
        ),
        (
            "interleaved_namespace_prefix_tool",
            vec![
                json!({"type":"text","text":"A"}),
                json!({"type":"tool_use","id":"call-ns","name":ns_read_upstream,"input":{"p":"x"}}),
                json!({"type":"text","text":"B"}),
            ],
            vec![
                ("message", "A", None),
                ("function_call", "read", Some("fs")),
                ("message", "B", None),
            ],
            "AB",
        ),
        (
            "tool_then_text_prefix_tool",
            vec![
                json!({"type":"tool_use","id":"call-1","name":"look","input":{"q":1}}),
                json!({"type":"text","text":"B"}),
            ],
            vec![("function_call", "look", None), ("message", "B", None)],
            "B",
        ),
        (
            "consecutive_tools",
            vec![
                json!({"type":"tool_use","id":"call-1","name":"first","input":{"a":1}}),
                json!({"type":"tool_use","id":"call-2","name":"second","input":{"b":2}}),
            ],
            vec![
                ("function_call", "first", None),
                ("function_call", "second", None),
            ],
            "",
        ),
        (
            "pure_text",
            vec![json!({"type":"text","text":"hello world"})],
            vec![("message", "hello world", None)],
            "hello world",
        ),
    ];

    for (label, blocks, expected_items, expected_output_text) in cases {
        let json_response = anthropic_message_to_responses_body_with_tool_bridge(
            &json!({
                "id": format!("msg-{label}"),
                "type": "message",
                "role": "assistant",
                "model": "claude-test",
                "content": blocks,
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 3, "output_tokens": 4}
            }),
            "claude-test",
            &anthropic_converted.tool_bridge,
        )
        .unwrap();
        assert_eq!(
            json_response["output_text"], expected_output_text,
            "{label} json"
        );
        let json_output = json_response["output"].as_array().unwrap();
        assert_eq!(json_output.len(), expected_items.len(), "{label} json len");
        for (item, (expected_type, expected_val, expected_ns)) in
            json_output.iter().zip(&expected_items)
        {
            assert_eq!(item["type"], *expected_type, "{label} json item type");
            if *expected_type == "message" {
                assert_eq!(
                    item["content"][0]["text"], *expected_val,
                    "{label} json text"
                );
            } else {
                assert_eq!(item["name"], *expected_val, "{label} json tool");
                assert_eq!(item["namespace"].as_str(), *expected_ns, "{label} json ns");
            }
        }

        let mut sse = String::from(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_sse\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-test\",\"content\":[],\"usage\":{\"input_tokens\":3}}}\n\n",
        );
        for (index, block) in blocks.iter().enumerate() {
            if block["type"] == "text" {
                let text = block["text"].as_str().unwrap();
                sse.push_str(&format!(
                    "event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":{index},\"content_block\":{{\"type\":\"text\",\"text\":\"\"}}}}\n\n"
                ));
                sse.push_str(&format!(
                    "event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":{index},\"delta\":{{\"type\":\"text_delta\",\"text\":{}}}}}\n\n",
                    serde_json::to_string(text).unwrap()
                ));
                sse.push_str(&format!(
                    "event: content_block_stop\ndata: {{\"type\":\"content_block_stop\",\"index\":{index}}}\n\n"
                ));
            } else {
                let id = block["id"].as_str().unwrap();
                let name = block["name"].as_str().unwrap();
                let partial = serde_json::to_string(&block["input"]).unwrap();
                sse.push_str(&format!(
                    "event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":{index},\"content_block\":{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"{name}\",\"input\":{{}}}}}}\n\n"
                ));
                sse.push_str(&format!(
                    "event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":{index},\"delta\":{{\"type\":\"input_json_delta\",\"partial_json\":{}}}}}\n\n",
                    serde_json::to_string(&partial).unwrap()
                ));
                sse.push_str(&format!(
                    "event: content_block_stop\ndata: {{\"type\":\"content_block_stop\",\"index\":{index}}}\n\n"
                ));
            }
        }
        sse.push_str("event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":4}}\n\n");
        sse.push_str("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n");

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut socket).await.unwrap();
            write_static_response(&mut socket, "text/event-stream", sse.as_bytes())
                .await
                .unwrap();
        });
        let (mut config, provider, model) = router_config(format!("http://{addr}/v1"));
        config.profiles[0].upstream_protocol =
            crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES.into();
        config.profiles[0].normalize();
        let router = LocalRouter::start(&config).await.unwrap();
        let endpoint = router.endpoint();
        let raw_sse = test_http_client()
            .post(format!("{}/responses", endpoint.base_url))
            .bearer_auth(&endpoint.token)
            .json(&json!({
                "model": model_alias(&provider, &model),
                "input": "hi",
                "tools": declared_tools,
                "stream": true,
            }))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let events = parse_responses_websocket_sse_events(&raw_sse).unwrap();
        let completed = events
            .iter()
            .find(|event| event["type"] == "response.completed")
            .unwrap()["response"]
            .clone();
        assert_eq!(
            completed["output_text"], expected_output_text,
            "{label} sse"
        );
        let sse_output = completed["output"].as_array().unwrap();
        assert_eq!(sse_output.len(), expected_items.len(), "{label} sse len");
        for (idx, (item, (expected_type, expected_val, expected_ns))) in
            sse_output.iter().zip(&expected_items).enumerate()
        {
            assert_eq!(item["type"], *expected_type, "{label} sse item {idx}");
            if *expected_type == "message" {
                assert_eq!(
                    item["content"][0]["text"], *expected_val,
                    "{label} sse text {idx}"
                );
            } else {
                assert_eq!(item["name"], *expected_val, "{label} sse tool {idx}");
                assert_eq!(
                    item["namespace"].as_str(),
                    *expected_ns,
                    "{label} sse ns {idx}"
                );
            }
        }
        let added_indices: Vec<u64> = events
            .iter()
            .filter(|event| event["type"] == "response.output_item.added")
            .map(|event| event["output_index"].as_u64().unwrap())
            .collect();
        let expected_indices: Vec<u64> = (0..expected_items.len() as u64).collect();
        assert_eq!(added_indices, expected_indices, "{label} added indices");
        let done_indices: Vec<u64> = events
            .iter()
            .filter(|event| event["type"] == "response.output_item.done")
            .map(|event| event["output_index"].as_u64().unwrap())
            .collect();
        assert_eq!(done_indices, expected_indices, "{label} done indices");
        if label.starts_with("interleaved") {
            let first_done = events
                .iter()
                .position(|event| {
                    event["type"] == "response.output_item.done" && event["output_index"] == 0
                })
                .unwrap();
            let second_message_added = events
                .iter()
                .position(|event| {
                    event["type"] == "response.output_item.added" && event["output_index"] == 2
                })
                .unwrap();
            assert!(
                first_done < second_message_added,
                "first message must finalize before second message opens: {events:?}"
            );
        }
        upstream_task.await.unwrap();
        router.stop().await.unwrap();
    }

    // Chat SSE: buffered prefix-sharing tool (`look` vs `lookup`) followed by trailing text `B`
    // flushes the pending tool before opening the second message item.
    let chat_sse = concat!(
        "data: {\"id\":\"c-int\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"A\"}}]}\n\n",
        "data: {\"id\":\"c-int\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-chat-look\",\"type\":\"function\",\"function\":{\"name\":\"look\",\"arguments\":\"{\\\"q\\\":1}\"}}]}}]}\n\n",
        "data: {\"id\":\"c-int\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"B\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let chat_task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = read_http_request(&mut socket).await.unwrap();
        write_static_response(&mut socket, "text/event-stream", chat_sse.as_bytes())
            .await
            .unwrap();
    });
    let (mut config, provider, model) = router_config(format!("http://{addr}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    config.profiles[0].normalize();
    let router = LocalRouter::start(&config).await.unwrap();
    let endpoint = router.endpoint();
    let raw_chat_sse = test_http_client()
        .post(format!("{}/responses", endpoint.base_url))
        .bearer_auth(&endpoint.token)
        .json(&json!({
            "model": model_alias(&provider, &model),
            "input": "hi",
            "tools": declared_tools,
            "stream": true,
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let chat_events = parse_responses_websocket_sse_events(&raw_chat_sse).unwrap();
    let chat_completed = chat_events
        .iter()
        .find(|event| event["type"] == "response.completed")
        .unwrap()["response"]
        .clone();
    assert_eq!(chat_completed["output_text"], "AB");
    let chat_output = chat_completed["output"].as_array().unwrap();
    assert_eq!(chat_output.len(), 3);
    assert_eq!(chat_output[0]["type"], "message");
    assert_eq!(chat_output[0]["content"][0]["text"], "A");
    assert_eq!(chat_output[1]["type"], "function_call");
    assert_eq!(chat_output[1]["name"], "look");
    assert_eq!(chat_output[2]["type"], "message");
    assert_eq!(chat_output[2]["content"][0]["text"], "B");
    chat_task.await.unwrap();
    router.stop().await.unwrap();
}

#[test]
fn anthropic_tool_result_preserves_interleaved_text_image_text_block_order() {
    let body = json!({
        "model": "claude-sonnet-4-6",
        "input": [
            {"type": "function_call", "call_id": "call-seq", "name": "inspect", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "call-seq", "output": [
                {"type": "input_text", "text": "before"},
                {"type": "input_image", "image_url": "data:image/png;base64,aGVsbG8="},
                {"type": "input_text", "text": "after"}
            ]}
        ],
        "tools": [{"type": "function", "name": "inspect", "parameters": {"type": "object"}}]
    });
    let anthropic = responses_to_anthropic_messages_body(&body).unwrap();
    let tool_result = &anthropic["messages"][1]["content"][0];
    assert_eq!(tool_result["type"], "tool_result");
    assert_eq!(tool_result["tool_use_id"], "call-seq");
    let content = tool_result["content"].as_array().unwrap();
    assert_eq!(content.len(), 3);
    assert_eq!(content[0], json!({"type": "text", "text": "before"}));
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["source"]["data"], "aGVsbG8=");
    assert_eq!(content[2], json!({"type": "text", "text": "after"}));
}

#[tokio::test]
async fn adapted_unknown_usage_is_omitted_while_zero_usage_is_preserved_in_request_logs() {
    assert!(sse_chat::chat_usage_to_responses_usage(&Value::Null).is_none());
    assert!(sse_chat::chat_usage_to_responses_usage(&json!({})).is_none());
    assert!(sse_chat::chat_usage_to_responses_usage(&json!("bad")).is_none());
    assert_eq!(
        sse_chat::chat_usage_to_responses_usage(
            &json!({"prompt_tokens": 0, "completion_tokens": 0})
        )
        .unwrap()["total_tokens"],
        0
    );

    assert!(
        anthropic_usage_to_responses_usage(&Value::Null, AnthropicInputTokens::Uncached).is_none()
    );
    assert!(
        anthropic_usage_to_responses_usage(&json!({}), AnthropicInputTokens::Uncached).is_none()
    );
    assert!(
        anthropic_usage_to_responses_usage(&json!("bad"), AnthropicInputTokens::Uncached).is_none()
    );
    assert_eq!(
        anthropic_usage_to_responses_usage(
            &json!({"input_tokens": 0, "output_tokens": 0}),
            AnthropicInputTokens::Uncached
        )
        .unwrap()["total_tokens"],
        0
    );

    let logs = tempfile::tempdir().unwrap();
    let chat_upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let chat_addr = chat_upstream.local_addr().unwrap();
    let anthropic_upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let anthropic_addr = anthropic_upstream.local_addr().unwrap();

    let chat_cases: Vec<(&str, bool, String, bool)> = vec![
        (
            "chat-json-omitted",
            false,
            json!({"id":"c1","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}).to_string(),
            false,
        ),
        (
            "chat-json-null",
            false,
            json!({"id":"c2","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":null}).to_string(),
            false,
        ),
        (
            "chat-json-empty",
            false,
            json!({"id":"c3","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{}}).to_string(),
            false,
        ),
        (
            "chat-json-zero",
            false,
            json!({"id":"c4","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":0,"completion_tokens":0}}).to_string(),
            true,
        ),
        (
            "chat-sse-omitted",
            true,
            "data: {\"id\":\"c5\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".to_string(),
            false,
        ),
        (
            "chat-sse-null",
            true,
            "data: {\"id\":\"c6\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":\"stop\"}],\"usage\":null}\n\ndata: [DONE]\n\n".to_string(),
            false,
        ),
        (
            "chat-sse-empty",
            true,
            "data: {\"id\":\"c7\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":\"stop\"}],\"usage\":{}}\n\ndata: [DONE]\n\n".to_string(),
            false,
        ),
        (
            "chat-sse-zero",
            true,
            "data: {\"id\":\"c8\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":0,\"completion_tokens\":0}}\n\ndata: [DONE]\n\n".to_string(),
            true,
        ),
    ];

    let anthropic_cases: Vec<(&str, bool, String, bool)> = vec![
        (
            "anth-json-omitted",
            false,
            json!({"id":"m1","type":"message","role":"assistant","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn"}).to_string(),
            false,
        ),
        (
            "anth-json-null",
            false,
            json!({"id":"m2","type":"message","role":"assistant","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":null}).to_string(),
            false,
        ),
        (
            "anth-json-empty",
            false,
            json!({"id":"m3","type":"message","role":"assistant","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{}}).to_string(),
            false,
        ),
        (
            "anth-json-zero",
            false,
            json!({"id":"m4","type":"message","role":"assistant","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":0,"output_tokens":0}}).to_string(),
            true,
        ),
        (
            "anth-sse-omitted",
            true,
            concat!(
                "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m5\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-test\",\"content\":[]}}\n\n",
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"ok\"}}\n\n",
                "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
                "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
            ).to_string(),
            false,
        ),
        (
            "anth-sse-null",
            true,
            concat!(
                "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m6\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-test\",\"content\":[],\"usage\":null}}\n\n",
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"ok\"}}\n\n",
                "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":null}\n\n",
                "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
            ).to_string(),
            false,
        ),
        (
            "anth-sse-empty",
            true,
            concat!(
                "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m7\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-test\",\"content\":[],\"usage\":{}}}\n\n",
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"ok\"}}\n\n",
                "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{}}\n\n",
                "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
            ).to_string(),
            false,
        ),
        (
            "anth-sse-zero",
            true,
            concat!(
                "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m8\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-test\",\"content\":[],\"usage\":{\"input_tokens\":0}}}\n\n",
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"ok\"}}\n\n",
                "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":0}}\n\n",
                "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
            ).to_string(),
            true,
        ),
    ];

    let chat_payloads: Vec<(bool, String)> = chat_cases
        .iter()
        .map(|(_, is_sse, payload, _)| (*is_sse, payload.clone()))
        .collect();
    let chat_task = tokio::spawn(async move {
        for (is_sse, payload) in chat_payloads {
            let (mut socket, _) = chat_upstream.accept().await.unwrap();
            let _ = read_http_request(&mut socket).await.unwrap();
            let content_type = if is_sse {
                "text/event-stream"
            } else {
                "application/json"
            };
            write_static_response(&mut socket, content_type, payload.as_bytes())
                .await
                .unwrap();
        }
    });

    let anth_payloads: Vec<(bool, String)> = anthropic_cases
        .iter()
        .map(|(_, is_sse, payload, _)| (*is_sse, payload.clone()))
        .collect();
    let anth_task = tokio::spawn(async move {
        for (is_sse, payload) in anth_payloads {
            let (mut socket, _) = anthropic_upstream.accept().await.unwrap();
            let _ = read_http_request(&mut socket).await.unwrap();
            let content_type = if is_sse {
                "text/event-stream"
            } else {
                "application/json"
            };
            write_static_response(&mut socket, content_type, payload.as_bytes())
                .await
                .unwrap();
        }
    });

    let (mut config, chat_provider, model) = router_config(format!("http://{chat_addr}/v1"));
    config.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    config.profiles[0].normalize();
    let mut anth_profile = config.profiles[0].clone();
    anth_profile.id = "anth-route".into();
    anth_profile.name = "Anthropic Relay".into();
    anth_profile.base_url = format!("http://{anthropic_addr}/v1");
    anth_profile.upstream_protocol = crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES.into();
    anth_profile.normalize();
    let anth_provider = anth_profile.provider_id().to_string();
    config.profiles.push(anth_profile);
    config
        .selected_models_by_provider
        .insert(anth_provider.clone(), vec![model.clone()]);
    config.route_request_log.enabled = true;
    config.route_request_log.backend = RouteRequestLogBackend::Sqlite;
    config.route_request_log.batch_size = 1;

    let router = LocalRouter::start_with_logger(
        &config,
        Arc::new(RouteRequestLogController::with_root(
            logs.path().to_path_buf(),
        )),
    )
    .await
    .unwrap();
    let endpoint = router.endpoint();
    let client = test_http_client();

    let mut expected_by_session = HashMap::new();
    for (provider_id, cases) in [
        (chat_provider.as_str(), &chat_cases),
        (anth_provider.as_str(), &anthropic_cases),
    ] {
        for (session, stream, _, expected_reported) in cases {
            expected_by_session.insert((*session).to_string(), *expected_reported);
            let response = client
                .post(format!("{}/responses", endpoint.base_url))
                .bearer_auth(&endpoint.token)
                .header("thread-id", *session)
                .json(&json!({
                    "model": model_alias(provider_id, &model),
                    "input": "hi",
                    "stream": *stream,
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::OK, "{session}");
            let text = response.text().await.unwrap();
            let final_response = if *stream {
                let events = parse_responses_websocket_sse_events(&text).unwrap();
                events
                    .into_iter()
                    .find(|event| event["type"] == "response.completed")
                    .unwrap()["response"]
                    .clone()
            } else {
                serde_json::from_str::<Value>(&text).unwrap()
            };
            assert_eq!(
                final_response.get("usage").is_some(),
                *expected_reported,
                "{session}: {final_response}"
            );
            if *expected_reported {
                assert_eq!(final_response["usage"]["total_tokens"], 0, "{session}");
            }
        }
    }

    chat_task.await.unwrap();
    anth_task.await.unwrap();
    router.stop().await.unwrap();

    let page = crate::route_request_log::query_route_request_logs(
        logs.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            page_size: 50,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(page.total, 16);
    for item in &page.items {
        let session = item.codex_session_id.as_deref().unwrap();
        let expected_reported = expected_by_session[session];
        assert_eq!(item.usage_reported, expected_reported, "{session}");
        assert_eq!(
            item.total_tokens,
            expected_reported.then_some(0),
            "{session}"
        );
    }

    let stats = crate::route_request_log::query_route_request_log_stats(
        logs.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            all_time: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(stats.summary.total, 16);
    assert_eq!(stats.summary.usage_reported_count, 4);
    assert_eq!(stats.summary.total_tokens_known_count, 4);
}

#[tokio::test]
#[ignore = "opt-in Chat SSE conversion benchmark"]
async fn sse_tool_conversion_benchmark() {
    let bridge = ResponsesToolBridge::default();
    let text = json!({"choices":[{"index":0,"delta":{"content":"hello"}}]});
    for count in [0, 8, 128, 1024] {
        let calls: Vec<_> = (0..count)
            .map(|index| {
                json!({
                    "index":index, "id":format!("call-{index}"), "type":"function",
                    "function":{"name":"lookup","arguments":"{}"}
                })
            })
            .collect();
        let first = json!({"choices":[{"index":0,"delta":{"tool_calls":calls}}]});
        let mut samples = Vec::new();
        for _ in 0..7 {
            let start = Instant::now();
            let mut state = ResponsesSseState::new("model", &bridge);
            let mut sink = BufferedTestDownstream::default();
            let mut accumulator = ChatSseAccumulator::for_streaming("model");
            state.start(&mut sink).await.unwrap();
            for event in std::iter::once(&first).chain(std::iter::repeat_n(&text, 2000)) {
                emit_chat_stream_event(&mut accumulator, &mut state, &mut sink, event)
                    .await
                    .unwrap();
            }
            let (_, usage, reason) = accumulator.finish_streaming(true, &bridge).unwrap();
            state.finish(&mut sink, usage, reason).await.unwrap();
            samples.push(start.elapsed().as_nanos());
            let terminal = sink.events.last().unwrap();
            assert_eq!(terminal["type"], "response.completed");
            assert_eq!(terminal["response"]["output_text"], "hello".repeat(2000));
            assert_eq!(
                terminal["response"]["output"].as_array().unwrap().len(),
                count + 1
            );
        }
        samples.sort_unstable();
        println!(
            "conversion tools={count} deltas=2000 median_ns={} samples={samples:?}",
            samples[3]
        );
    }
}

#[tokio::test]
async fn sse_message_parts_keep_first_seen_indices_across_interleaved_deltas() {
    for refusal_first in [false, true] {
        let mut deltas = [
            json!({"content":"A"}),
            json!({"refusal":"B"}),
            json!({"content":"C"}),
            json!({"refusal":"D"}),
        ];
        if refusal_first {
            deltas.swap(0, 1);
        }
        let chunks = deltas.map(|delta| json!({"choices":[{"delta":delta}]}));
        let events = collect_responses_events_from_chat_stream(&chunks).await;
        let output = response_output(&events);
        assert_eq!(output.len(), 1);
        let parts = output[0]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        let text_index = usize::from(refusal_first);
        assert_eq!(parts[text_index]["text"], "AC");
        assert_eq!(parts[1 - text_index]["refusal"], "BD");
        for kind in ["response.content_part.added", "response.content_part.done"] {
            let matching: Vec<_> = events.iter().filter(|e| e["type"] == kind).collect();
            assert_eq!(matching.len(), 2);
            for (index, part) in parts.iter().enumerate() {
                let event = matching
                    .iter()
                    .find(|e| e["content_index"] == index)
                    .unwrap();
                assert_eq!(event["part"]["type"], part["type"]);
                if kind == "response.content_part.done" {
                    assert_eq!(event["part"], *part);
                }
            }
        }
    }
}

#[tokio::test]
async fn sse_interleaved_reasoning_text_and_tools_finish_each_item_once() {
    let deltas = [
        json!({"content":"A"}),
        json!({"content":"B"}),
        json!({"tool_calls":[{"id":"one","index":1,"function":{"name":"first","arguments":"{}"}}]}),
        json!({"reasoning_content":"C"}),
        json!({"reasoning_content":"D"}),
        json!({"tool_calls":[{"id":"two","index":2,"function":{"name":"second","arguments":"{}"}}]}),
        json!({"content":"E"}),
        json!({"reasoning_content":"F"}),
        json!({"content":"G"}),
    ];
    let chunks = deltas.map(|delta| json!({"choices":[{"delta":delta}]}));
    let events = collect_responses_events_from_chat_stream(&chunks).await;
    let terminal = events.last().unwrap();
    assert_eq!(terminal["type"], "response.completed");
    assert_eq!(terminal["response"]["output_text"], "ABEG");
    let output = terminal["response"]["output"].as_array().unwrap();
    assert_eq!(output.len(), 7);
    assert_eq!(output[0]["content"][0]["text"], "AB");
    assert_eq!(output[1]["name"], "first");
    assert_eq!(output[2]["content"][0]["text"], "CD");
    assert_eq!(output[3]["name"], "second");
    assert_eq!(output[4]["content"][0]["text"], "E");
    assert_eq!(output[5]["content"][0]["text"], "F");
    assert_eq!(output[6]["content"][0]["text"], "G");
    let mut added = Vec::new();
    let mut done = Vec::new();
    for event in &events {
        match event["type"].as_str() {
            Some("response.output_item.added") => {
                let index = added.len();
                assert_eq!(event["output_index"], index);
                assert_eq!(event["item"]["id"], output[index]["id"]);
                added.push(index);
            }
            Some("response.output_item.done") => {
                let index = event["output_index"].as_u64().unwrap() as usize;
                assert!(index < added.len());
                assert_eq!(event["item"], output[index]);
                done.push(index);
            }
            _ => {}
        }
    }
    assert_eq!(added.len(), output.len());
    assert_eq!(done, [0, 2, 4, 5, 1, 3, 6]);
}

// 【自动化测试】本地路由 - 正文和工具增量附带的空 reasoning_content 不得拆分回答或追加输出项
#[tokio::test]
async fn sse_empty_reasoning_delta_does_not_split_later_output() {
    let chunks = [
        json!({"content":"Hello", "reasoning_content":""}),
        json!({"content":" world", "reasoning_content":""}),
        json!({"reasoning_content":"", "tool_calls":[{"id":"call","index":0,"function":{"name":"lookup","arguments":"{"}}]}),
        json!({"reasoning_content":"", "tool_calls":[{"index":0,"function":{"arguments":"}"}}]}),
        json!({"content":"", "reasoning_content":""}),
    ]
    .map(|delta| json!({"choices":[{"delta":delta}]}));
    let events = collect_responses_events_from_chat_stream(&chunks).await;
    let output = response_output(&events);
    let kinds = output
        .iter()
        .map(|item| item["type"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(kinds, ["reasoning", "message", "function_call"]);
    assert_eq!(output[1]["content"][0]["text"], "Hello world");
    assert_eq!(output[2]["arguments"], "{}");
}

#[tokio::test]
async fn sse_tool_invalid_fields_cannot_overwrite_or_append_to_slot_zero() {
    let bridge = ResponsesToolBridge::default();
    for (field, value) in [
        ("index", json!(-1)),
        ("index", json!(1.5)),
        ("index", json!("private-value")),
        ("index", json!(usize::MAX)),
        ("type", json!(false)),
        ("type", json!("private-value")),
        ("function", json!("private-value")),
        ("id", json!(42)),
    ] {
        let mut state = ResponsesSseState::new("model", &bridge);
        let mut sink = BufferedTestDownstream::default();
        let mut accumulator = ChatSseAccumulator::new("model");
        let mut streaming = ChatSseAccumulator::for_streaming("model");
        let wrap = |call: Value| json!({"choices":[{"delta":{"tool_calls":[call]}}]});
        let first = wrap(json!({"id":"original","function":{"name":"lookup","arguments":"{}"}}));
        accumulator.ingest(&first).unwrap();
        emit_chat_stream_event(&mut streaming, &mut state, &mut sink, &first)
            .await
            .unwrap();
        let emitted = sink.events.len();
        let mut call = json!({"id":"other","function":{"arguments":"private-value"}});
        call[field] = value;
        let bad = wrap(call);
        let error = accumulator.ingest(&bad).unwrap_err().to_string();
        assert!(
            error.contains(field) && !error.contains("private-value"),
            "{error}"
        );
        assert_eq!(accumulator.tool_calls[&0].id, "original");
        assert_eq!(accumulator.tool_calls[&0].arguments, "{}");
        assert_eq!(
            emit_chat_stream_event(&mut streaming, &mut state, &mut sink, &bad)
                .await
                .unwrap_err()
                .to_string(),
            error
        );
        assert_eq!(sink.events.len(), emitted);
        assert_eq!(state.tools[&0].arguments, "{}");
    }
}

#[tokio::test]
async fn sse_tool_reused_index_rejects_conflicting_call_ids() {
    let bridge = ResponsesToolBridge::default();
    let mut state = ResponsesSseState::new("model", &bridge);
    let mut sink = BufferedTestDownstream::default();
    let mut accumulator = ChatSseAccumulator::new("model");
    let mut streaming = ChatSseAccumulator::for_streaming("model");
    for id in ["first", "first", "second"] {
        let event = json!({"choices":[{"delta":{"tool_calls":[{"index":3,"id":id,"function":{"arguments":"x"}}]}}]});
        let buffered = accumulator.ingest(&event);
        let streamed = emit_chat_stream_event(&mut streaming, &mut state, &mut sink, &event).await;
        if id == "second" {
            for error in [buffered.unwrap_err(), streamed.unwrap_err()] {
                assert!(error.to_string().contains("index=3"));
                assert!(!error.to_string().contains("second"));
            }
        } else {
            buffered.unwrap();
            streamed.unwrap();
        }
    }
    assert_eq!(accumulator.tool_calls[&3].arguments, "xx");
    assert_eq!(state.tools[&3].arguments, "xx");
}

#[tokio::test]
async fn sse_tool_late_arguments_survive_text_and_repeated_flushes() {
    let bridge = ResponsesToolBridge::default();
    let mut state = ResponsesSseState::new("model", &bridge);
    let mut sink = BufferedTestDownstream::default();
    let mut streaming = ChatSseAccumulator::for_streaming("model");
    for delta in [
        json!({"tool_calls":[{"index":null,"type":null,"id":"call","function":{"name":"lookup","arguments":"{"}}]}),
        json!({"content":"A"}),
        json!({"function_call":{"arguments":"}"}}),
        json!({"content":"B"}),
        json!({"content":"C"}),
    ] {
        emit_chat_stream_event(
            &mut streaming,
            &mut state,
            &mut sink,
            &json!({"choices":[{"delta":delta}]}),
        )
        .await
        .unwrap();
    }
    state.finish(&mut sink, None, None).await.unwrap();
    let response = &sink.events.last().unwrap()["response"];
    assert_eq!(response["output"][0]["arguments"], "{}");
    assert_eq!(response["output_text"], "ABC");
    assert_eq!(response["output"].as_array().unwrap().len(), 2);
    assert_eq!(
        sink.events
            .iter()
            .filter(|event| event["type"] == "response.function_call_arguments.delta")
            .map(|event| event["delta"].as_str().unwrap())
            .collect::<String>(),
        "{}"
    );
}

#[tokio::test]
async fn sse_tool_undeclared_name_fragments_have_one_consistent_name() {
    for legacy in [false, true] {
        let chunks = [("lo", ""), ("ok", ""), ("up", "{}")].map(|(name, arguments)| {
            let function = json!({"name":name, "arguments":arguments});
            let delta = if legacy {
                json!({"function_call":function})
            } else {
                json!({"tool_calls":[{"index":2,"id":"call","function":function}]})
            };
            json!({"choices":[{"delta":delta}]})
        });
        let events = collect_responses_events_from_chat_stream(&chunks).await;
        assert_eq!(events.last().unwrap()["type"], "response.completed");
        let output = response_output(&events);
        assert_eq!(output.len(), 1);
        assert_eq!(output[0]["name"], "lookup");
        assert_eq!(output[0]["arguments"], "{}");
        for kind in ["response.output_item.added", "response.output_item.done"] {
            let mut matching = events.iter().filter(|e| e["type"] == kind);
            let item = &matching.next().unwrap()["item"];
            assert_eq!(item["name"], "lookup");
            assert_eq!(item["call_id"], output[0]["call_id"]);
            assert!(matching.next().is_none());
        }
    }
}

#[tokio::test]
async fn sse_tool_cannot_change_a_published_name_after_arguments() {
    let chunks = [("lookup", "{}"), ("private-suffix", "")].map(|(name, arguments)| {
        json!({"choices":[{"delta":{"tool_calls":[
            {"index":0,"function":{"name":name,"arguments":arguments}}
        ]}}]})
    });
    let events = collect_responses_events_from_chat_stream(&chunks).await;
    assert_eq!(events.last().unwrap()["type"], "response.failed");
    assert!(
        events
            .iter()
            .any(|e| e["type"] == "response.function_call_arguments.delta")
    );
    assert!(
        !events
            .iter()
            .any(|e| e["type"] == "response.output_item.done")
    );
    assert!(
        !serde_json::to_string(&events)
            .unwrap()
            .contains("private-suffix")
    );
}

#[tokio::test]
async fn sse_tool_late_id_keeps_the_published_id_and_rejects_subsequent_conflicts() {
    let first = json!({"choices":[{"delta":{"tool_calls":[
        {"index":2,"function":{"name":"lookup","arguments":"{"}}
    ]}}]});
    let late = json!({"choices":[{"delta":{"tool_calls":[
        {"index":2,"id":"late","function":{"arguments":"}"}}
    ]}}]});
    let events = collect_responses_events_from_chat_stream(&[first.clone(), late.clone()]).await;
    let output = response_output(&events);
    assert_eq!(output.len(), 1);
    assert_eq!(output[0]["arguments"], "{}");
    let id = output[0]["call_id"].as_str().unwrap();
    assert!(id.starts_with("call_codey_"));
    for kind in ["response.output_item.added", "response.output_item.done"] {
        let event = events.iter().find(|event| event["type"] == kind).unwrap();
        assert_eq!(event["item"]["call_id"], id);
    }
    let conflict = json!({"choices":[{"delta":{"tool_calls":[
        {"index":2,"id":"private-conflict","function":{"arguments":"private-args"}}
    ]}}]});
    let events = collect_responses_events_from_chat_stream(&[first, late, conflict]).await;
    assert_eq!(events.last().unwrap()["type"], "response.failed");
    assert_eq!(
        events
            .iter()
            .filter(|e| responses_event_is_terminal(e))
            .count(),
        1
    );
    assert!(!serde_json::to_string(&events).unwrap().contains("private-"));
}

#[tokio::test]
async fn sse_tool_invalid_choice_or_name_never_enters_the_main_output() {
    for (choice, field) in [
        (
            json!({"index":"0","delta":{"content":"private-text"}}),
            "choices[].index",
        ),
        (
            json!({"index":-1,"delta":{"content":"private-text"}}),
            "choices[].index",
        ),
        (
            json!({"delta":{"tool_calls":[{"index":3,"function":{"name":42}}]}}),
            "function.name",
        ),
        (
            json!({"delta":{"function_call":{"name":false}}}),
            "function_call.name",
        ),
    ] {
        let event = json!({"choices":[choice]});
        let body = format!("data: {event}\n\ndata: [DONE]\n\n");
        let error = parse_chat_completion_sse_bytes(body.as_bytes(), "model").unwrap_err();
        assert!(error.to_string().contains(field), "{error:#}");
        let events = collect_responses_events_from_chat_stream(&[event]).await;
        assert_eq!(events.last().unwrap()["type"], "response.failed");
        assert!(
            events
                .iter()
                .all(|e| e["type"] != "response.output_item.added")
        );
    }
}

#[test]
fn non_streaming_error_envelope_with_delta_fails_cleanly() {
    let bridge = ResponsesToolBridge::default();
    let chat_err = chat_completion_to_responses_body_with_tool_bridge(
        json!({
            "error": {"message": "rate limit exceeded", "type": "rate_limit_error"},
            "choices": [{"delta": {"content": "ignored"}}]
        }),
        "gpt-5.4",
        &bridge,
    )
    .unwrap_err();
    let chat_failure = chat_err
        .downcast_ref::<UpstreamStreamFailure>()
        .expect("expected structured UpstreamStreamFailure");
    assert_eq!(chat_failure.0["error"]["type"], "rate_limit_error");
    assert_eq!(chat_failure.0["error"]["message"], "rate limit exceeded");

    let anthropic_err = anthropic_message_to_responses_body(
        &json!({
            "type": "error",
            "error": {"type": "overloaded_error", "message": "upstream overloaded"},
            "delta": {"text": "ignored"}
        }),
        "claude-sonnet-4-5",
    )
    .unwrap_err();
    let anthropic_failure = anthropic_err
        .downcast_ref::<UpstreamStreamFailure>()
        .expect("expected structured UpstreamStreamFailure");
    assert_eq!(anthropic_failure.0["error"]["type"], "overloaded_error");
    assert_eq!(
        anthropic_failure.0["error"]["message"],
        "upstream overloaded"
    );
}

#[test]
fn persistent_disabled_sentinel_skips_headroom_and_strips_on_siwc_and_xai() {
    let mut disabled_claude = json!({
        "model": "claude-sonnet-4-5",
        "reasoning": {"effort": "disabled"}
    });
    assert!(!ensure_omitted_reasoning_output_limit(
        &mut disabled_claude,
        ProtocolBridge::ResponsesToChatCompletions,
    ));
    assert!(disabled_claude.get("max_output_tokens").is_none());

    let mut persistent_claude = json!({
        "model": "claude-sonnet-4-5",
        "reasoning": {"effort": "persistent"}
    });
    assert!(ensure_omitted_reasoning_output_limit(
        &mut persistent_claude,
        ProtocolBridge::ResponsesToChatCompletions,
    ));
    assert!(persistent_claude.get("max_output_tokens").is_some());

    // 仅含 reasoning.effort="disabled" 时清理整个 reasoning 对象。
    let mut only_disabled = json!({
        "model": "gpt-5.4",
        "reasoning": {"effort": "disabled"}
    });
    assert!(strip_disabled_reasoning_sentinel(&mut only_disabled));
    assert!(only_disabled.get("reasoning").is_none());

    // 同时包含 summary 时仅移除 effort，保留 summary。
    let mut with_summary = json!({
        "model": "gpt-5.4",
        "reasoning": {"effort": "DISABLED", "summary": "auto"}
    });
    assert!(strip_disabled_reasoning_sentinel(&mut with_summary));
    assert_eq!(with_summary["reasoning"], json!({"summary": "auto"}));

    // xAI Responses 清理路径同样移除 disabled 哨兵。
    let mut xai_body = json!({
        "model": "grok-4",
        "reasoning": {"effort": "disabled"}
    });
    xai::prepare_xai_native_request(&mut xai_body).unwrap();
    assert!(xai_body.get("reasoning").is_none());
}
