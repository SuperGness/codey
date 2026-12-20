use super::*;

pub(crate) enum RequestLogObservedChunk {
    Bytes(Bytes, Instant, OwnedSemaphorePermit),
    Terminal(Value, Instant),
    Dropped(&'static str),
}

pub(crate) struct RequestLogResponseTap {
    pub(crate) sender: Option<mpsc::Sender<RequestLogObservedChunk>>,
    pub(crate) queue_budget: Arc<Semaphore>,
    pub(crate) probe: RouteRequestLogProbe,
}

impl RequestLogResponseTap {
    pub(crate) fn new(probe: RouteRequestLogProbe) -> Self {
        // 原始分块仍受字节预算限制。多出的一个位置只放终态元数据或丢弃原因。
        let (sender, mut receiver) =
            mpsc::channel::<RequestLogObservedChunk>(REQUEST_LOG_TAP_QUEUE_CHUNKS + 1);
        let worker = probe.clone();
        let finish_guard = probe.defer_finish();
        tokio::spawn(async move {
            let _finish_guard = finish_guard;
            let mut reader = RequestLogMetadataProjector::default();
            while let Some(chunk) = receiver.recv().await {
                match chunk {
                    RequestLogObservedChunk::Bytes(bytes, at, _permit) => {
                        if let Err(reason) = reader.observe(&bytes, &worker, at) {
                            worker.discard_projected_usage(reason);
                            return;
                        }
                    }
                    RequestLogObservedChunk::Terminal(event, at) => {
                        crate::route_request_log::observe_upstream_response_model(
                            Some(&worker),
                            &event,
                        );
                        worker.observe_event_at(&event, at);
                        return;
                    }
                    RequestLogObservedChunk::Dropped(reason) => {
                        worker.discard_projected_usage(reason);
                        return;
                    }
                }
            }
            if !reader.stack.is_empty() {
                worker.discard_projected_usage("usage_projection_failed");
            }
        });
        Self {
            sender: Some(sender),
            queue_budget: Arc::new(Semaphore::new(REQUEST_LOG_TAP_QUEUE_CHUNKS)),
            probe,
        }
    }

    pub(crate) fn observe(&mut self, chunk: &Bytes) {
        let Some(sender) = self.sender.as_ref() else {
            return;
        };
        let at = Instant::now();
        let permits = chunk
            .len()
            .div_ceil(REQUEST_LOG_TAP_CHUNK_BYTES)
            .clamp(1, REQUEST_LOG_TAP_QUEUE_CHUNKS) as u32;
        let observed = match Arc::clone(&self.queue_budget).try_acquire_many_owned(permits) {
            Ok(permit) => RequestLogObservedChunk::Bytes(chunk.clone(), at, permit),
            Err(_) => {
                // 不等待消费者。完整的终态只提取一次小字段，仍按到达顺序提交，
                // 避免尚未出队的 response.created 反过来覆盖最终用量。
                let mut terminal = None;
                let mut reader = RequestLogMetadataProjector::default();
                let mut reason = "observer_queue_full";
                if (memchr::memmem::find(chunk, b"\"usage\"").is_some()
                    || memchr::memmem::find(chunk, b"\\u").is_some())
                    && let Err(error) = reader.feed(chunk, |event, _| {
                        if (responses_event_is_terminal(&event) || event.get("type").is_none())
                            && (event.pointer("/response/usage").is_some()
                                || event.get("usage").is_some())
                        {
                            terminal = Some(event);
                        }
                    })
                {
                    terminal = None;
                    reason = error;
                }
                if !reader.stack.is_empty() {
                    terminal = None;
                    reason = INVALID_METADATA;
                }
                match terminal {
                    Some(event) => RequestLogObservedChunk::Terminal(event, at),
                    None => {
                        self.probe.mark_usage_unavailable(reason);
                        RequestLogObservedChunk::Dropped(reason)
                    }
                }
            }
        };
        let last = !matches!(observed, RequestLogObservedChunk::Bytes(..));
        match sender.try_send(observed) {
            Ok(()) if !last => return,
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.probe.mark_usage_unavailable("observer_queue_full")
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.probe.mark_usage_unavailable("usage_projection_failed")
            }
            Ok(()) => {}
        }
        self.finish();
    }

    pub(crate) fn finish(&mut self) {
        self.sender = None;
    }
}

/// 增量计数字符，跳过 JSON 编码和 UTF-8 延续字节；不缓冲输出正文。
#[derive(Default)]
struct ProjectedDeltaCounter {
    quarters: u64,
    escaped: bool,
    unicode_remaining: u8,
    unicode_value: u16,
}

impl ProjectedDeltaCounter {
    fn observe_plain_bytes(&mut self, mut bytes: &[u8]) {
        if self.escaped || self.unicode_remaining > 0 {
            while let Some((&byte, rest)) = bytes.split_first() {
                self.observe(byte);
                bytes = rest;
                if !self.escaped && self.unicode_remaining == 0 {
                    break;
                }
            }
        }
        let mut added = 0_u64;
        for &byte in bytes {
            if byte < 128 {
                added += 1;
            } else if byte >= 0xc2 {
                added += 4;
            }
        }
        self.quarters = self.quarters.saturating_add(added);
    }

    fn observe(&mut self, byte: u8) {
        if self.unicode_remaining > 0 {
            let Some(digit) = (byte as char).to_digit(16) else {
                self.unicode_remaining = 0;
                return;
            };
            self.unicode_value = (self.unicode_value << 4) | digit as u16;
            self.unicode_remaining -= 1;
            if self.unicode_remaining == 0 && !(0xdc00..=0xdfff).contains(&self.unicode_value) {
                self.quarters =
                    self.quarters
                        .saturating_add(if self.unicode_value < 128 { 1 } else { 4 });
            }
        } else if self.escaped {
            self.escaped = false;
            if byte == b'u' {
                self.unicode_remaining = 4;
                self.unicode_value = 0;
            } else {
                self.quarters = self.quarters.saturating_add(1);
            }
        } else if byte == b'\\' {
            self.escaped = true;
        } else if byte != b'"' && byte < 128 {
            self.quarters = self.quarters.saturating_add(1);
        } else if byte >= 0xc2 {
            self.quarters = self.quarters.saturating_add(4);
        }
    }
}

// 只保留已知协议路径的元数据，字段的别名和优先级统一由日志采集器解释。
// 响应正文、工具参数、大数组不进入投影，delta 只累计估算用量。
fn projected_key(scope: &str, key: &str) -> &'static str {
    let keys: &[&str] = match scope {
        "root" => &[
            "response",
            "message",
            "usage",
            "type",
            "model",
            "service_tier",
            "status",
            "error",
            "code",
            "delta",
        ],
        "response" => &["usage", "model", "service_tier", "status", "error"],
        "message" => &["usage", "model"],
        "error" => &["code", "type"],
        _ => usage_fields(scope),
    };
    keys.iter()
        .copied()
        .find(|candidate| *candidate == key)
        .unwrap_or("")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    FirstKey,
    Key,
    Colon,
    FirstItem,
    Value,
    Comma,
}

struct Container {
    scope: &'static str,
    key: &'static str,
    array: bool,
    phase: Phase,
    value: Value,
}

impl Container {
    fn new(scope: &'static str, array: bool) -> Self {
        Self {
            scope: if array { "" } else { scope },
            key: "",
            array,
            phase: if array {
                Phase::FirstItem
            } else {
                Phase::FirstKey
            },
            // 保留容器类型。计数位置出现空对象或数组时也要让用量校验报告错误。
            value: if array {
                Value::Array(Vec::new())
            } else {
                Value::Object(Default::default())
            },
        }
    }

    fn set(&mut self, value: Value) {
        if !self.key.is_empty() && !value.is_null() {
            self.value[self.key] = value;
        }
        self.key = "";
        self.phase = Phase::Comma;
    }
}

// 上游既可能返回普通 JSON，也可能按 SSE 的 data 行分片。跳过注释和其他字段。
#[derive(Clone, Copy, PartialEq, Eq)]
enum WireLine {
    Prefix(usize),
    Skip,
    Data,
    Raw,
}

impl Default for WireLine {
    fn default() -> Self {
        Self::Prefix(0)
    }
}

#[derive(Default)]
pub(crate) struct RequestLogMetadataProjector {
    stack: Vec<Container>,
    line: WireLine,
    in_string: bool,
    escaped: bool,
    string: Vec<u8>,
    overflow: bool,
    scalar: bool,
    event_type_has_output_delta: bool,
    event_delta_quarters: u64,
    delta_counter: ProjectedDeltaCounter,
}

const INVALID_METADATA: &str = "usage_projection_failed";
const METADATA_LIMIT: &str = "usage_projection_limit_exceeded";

impl RequestLogMetadataProjector {
    pub(crate) fn observe(
        &mut self,
        bytes: &[u8],
        probe: &RouteRequestLogProbe,
        at: Instant,
    ) -> std::result::Result<(), &'static str> {
        self.feed(bytes, |event, quarters| {
            let kind = event.get("type").and_then(Value::as_str);
            if quarters > 0 && kind.is_some_and(responses_event_type_has_user_content) {
                probe.mark_first_downstream_content_at(at);
            }
            if quarters > 0 && kind.is_some_and(crate::route_request_log::is_output_delta_event) {
                probe.observe_output_delta_estimate(quarters, at);
            }
            crate::route_request_log::observe_upstream_response_model(Some(probe), &event);
            probe.observe_event_at(&event, at);
        })
    }

    fn feed(
        &mut self,
        bytes: &[u8],
        mut emit: impl FnMut(Value, u64),
    ) -> std::result::Result<(), &'static str> {
        let mut i = 0;
        while i < bytes.len() {
            let start = i;
            let byte = bytes[i];
            i += 1;
            if self.line != WireLine::Raw {
                if matches!(byte, b'\r' | b'\n') {
                    if self.in_string {
                        return Err(INVALID_METADATA);
                    }
                    self.line = WireLine::Prefix(0);
                } else {
                    match self.line {
                        WireLine::Prefix(0) if byte == b'{' => self.line = WireLine::Raw,
                        WireLine::Prefix(0)
                            if byte.is_ascii_whitespace() || matches!(byte, 0xef | 0xbb | 0xbf) =>
                        {
                            continue;
                        }
                        WireLine::Prefix(n) => {
                            self.line = if byte != b"data:"[n] {
                                WireLine::Skip
                            } else if n == 4 {
                                WireLine::Data
                            } else {
                                WireLine::Prefix(n + 1)
                            };
                            continue;
                        }
                        WireLine::Skip => {
                            i += memchr::memchr2(b'\r', b'\n', &bytes[i..])
                                .unwrap_or(bytes.len() - i);
                            continue;
                        }
                        _ => {}
                    }
                }
            }
            let depth = self.stack.len();
            let Some(frame) = self.stack.last_mut() else {
                if byte == b'{' {
                    self.event_delta_quarters = 0;
                    self.stack.push(Container::new("root", false));
                }
                continue;
            };
            if self.in_string {
                let delta = frame.key == "delta";
                if !self.escaped && byte == b'"' {
                    self.in_string = false;
                    if delta {
                        self.event_delta_quarters = self.delta_counter.quarters;
                        frame.set(Value::Null);
                    } else if matches!(frame.phase, Phase::Key | Phase::FirstKey) {
                        frame.key = if self.overflow || frame.scope.is_empty() {
                            ""
                        } else {
                            projected_key(frame.scope, &decoded_field(&self.string)?)
                        };
                        frame.phase = Phase::Colon;
                    } else if !self.overflow && !frame.key.is_empty() {
                        frame.set(Value::String(decoded_field(&self.string)?.into_owned()));
                    } else if !frame.key.is_empty()
                        && (frame.scope == "usage" || frame.scope.ends_with("_details"))
                    {
                        return Err(METADATA_LIMIT);
                    } else {
                        frame.set(Value::Null);
                    }
                    continue;
                }
                if byte < b' ' {
                    return Err(INVALID_METADATA);
                }
                if self.escaped || byte == b'\\' {
                    self.escaped = !self.escaped;
                    if delta {
                        self.delta_counter.observe(byte);
                    }
                } else {
                    let end =
                        memchr::memchr2(b'"', b'\\', &bytes[i..]).map_or(bytes.len(), |n| i + n);
                    if delta {
                        self.delta_counter.observe_plain_bytes(&bytes[i - 1..end]);
                    }
                    i = end;
                }
                if !delta && !self.overflow && !frame.scope.is_empty() {
                    let span = &bytes[start..i];
                    if self.string.len() + span.len() <= REQUEST_LOG_METADATA_STRING_BYTES {
                        self.string.extend_from_slice(span);
                    } else {
                        self.overflow = true;
                    }
                }
                continue;
            }
            if self.scalar {
                if !byte.is_ascii_whitespace() && !matches!(byte, b',' | b'}' | b']') {
                    if !frame.key.is_empty() {
                        if self.string.len() >= REQUEST_LOG_USAGE_SCALAR_BYTES {
                            return Err(INVALID_METADATA);
                        }
                        self.string.push(byte);
                    }
                    continue;
                }
                let value = if frame.key.is_empty() {
                    Value::Null
                } else {
                    serde_json::from_slice::<Value>(&self.string).map_err(|_| INVALID_METADATA)?
                };
                frame.set(value);
                self.scalar = false;
            }
            if byte.is_ascii_whitespace() {
                continue;
            }
            match (frame.phase, byte) {
                (Phase::Key | Phase::FirstKey | Phase::FirstItem | Phase::Value, b'"') => {
                    self.in_string = true;
                    self.string.clear();
                    self.overflow = false;
                    self.delta_counter = ProjectedDeltaCounter::default();
                }
                (Phase::Colon, b':') => frame.phase = Phase::Value,
                (Phase::Comma, b',') => {
                    frame.phase = if frame.array {
                        Phase::Value
                    } else {
                        Phase::Key
                    }
                }
                (Phase::FirstItem | Phase::Value, b'{' | b'[') => {
                    if depth >= REQUEST_LOG_USAGE_NESTING_DEPTH {
                        return Err(METADATA_LIMIT);
                    }
                    let scope = frame.key;
                    self.stack.push(Container::new(scope, byte == b'['));
                }
                (Phase::Comma | Phase::FirstKey | Phase::FirstItem, b'}' | b']') => {
                    if frame.array != (byte == b']') {
                        return Err(INVALID_METADATA);
                    }
                    let value = self.stack.pop().unwrap().value;
                    if let Some(parent) = self.stack.last_mut() {
                        parent.set(value);
                    } else {
                        self.event_type_has_output_delta = value
                            .get("type")
                            .and_then(Value::as_str)
                            .is_some_and(crate::route_request_log::is_output_delta_event);
                        emit(value, self.event_delta_quarters);
                    }
                }
                (Phase::FirstItem | Phase::Value, b'-' | b'0'..=b'9' | b'n' | b'f' | b't') => {
                    self.scalar = true;
                    self.string.clear();
                    self.string.push(byte);
                }
                _ => return Err(INVALID_METADATA),
            }
        }
        Ok(())
    }
}

fn decoded_field(bytes: &[u8]) -> std::result::Result<Cow<'_, str>, &'static str> {
    let text = std::str::from_utf8(bytes).map_err(|_| INVALID_METADATA)?;
    if !bytes.contains(&b'\\') {
        return Ok(Cow::Borrowed(text));
    }
    serde_json::from_str::<String>(&format!("\"{text}\""))
        .map(Cow::Owned)
        .map_err(|_| INVALID_METADATA)
}

#[cfg(test)]
mod billing_tests {
    use super::*;

    #[test]
    fn malformed_counts_must_not_disappear_when_projected() {
        for invalid in [
            json!({"output_tokens":[]}),
            json!({"total_tokens":{}}),
            json!({"input_tokens_details":[]}),
            json!({"output_tokens_details":{"reasoning_tokens":{"value":3}}}),
            json!({"prompt_tokens":-1}),
        ] {
            let mut usage = json!({"input_tokens":11,"output_tokens":5});
            usage
                .as_object_mut()
                .unwrap()
                .extend(invalid.as_object().unwrap().clone());
            let event = json!({"type":"response.completed","response":{"usage":usage}});
            let bytes = serde_json::to_vec(&event).unwrap();
            let probe = RouteRequestLogProbe::detached_test_probe();
            let mut reader = RequestLogMetadataProjector::default();
            for byte in bytes.chunks(1) {
                reader.observe(byte, &probe, Instant::now()).unwrap();
            }
            assert_eq!(
                probe.projected_metadata_for_test().2.as_deref(),
                Some("invalid_token_usage"),
                "{invalid}"
            );
            assert_eq!(probe.token_usage_for_test().total_tokens, None);
        }
    }

    #[test]
    fn unrelated_metadata_cannot_change_status_usage_or_error_code() {
        let bytes = br#"data: {"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":11,"output_tokens":5}},"metadata":{"status":"failed","code":"private","usage":{"total_tokens":999}}}"#;
        for split in [1, 7, bytes.len()] {
            let probe = RouteRequestLogProbe::detached_test_probe();
            let mut reader = RequestLogMetadataProjector::default();
            for chunk in bytes.chunks(split) {
                reader.observe(chunk, &probe, Instant::now()).unwrap();
            }
            assert_eq!(probe.token_usage_for_test().total_tokens, Some(16));
            let (status, error, _) = probe.projected_metadata_for_test();
            assert_eq!(status.as_deref(), Some("succeeded"));
            assert_eq!(error, None);
        }
    }

    #[test]
    fn escaped_metadata_matches_the_decoded_upstream_object() {
        let bytes = br#"data: {"t\u0079pe":"response.failed","response":{"model":"vendor\/m\u00e9","error":{"code":"rate\u005flimit"},"us\u0061ge":{"input_tokens":4,"output_tokens":2}}}"#;
        let probe = RouteRequestLogProbe::detached_test_probe();
        let mut reader = RequestLogMetadataProjector::default();
        for chunk in bytes.chunks(1) {
            reader.observe(chunk, &probe, Instant::now()).unwrap();
        }
        assert_eq!(
            probe.upstream_response_model_for_test().as_deref(),
            Some("vendor/mé")
        );
        assert_eq!(probe.token_usage_for_test().total_tokens, Some(6));
        let (status, error, _) = probe.projected_metadata_for_test();
        assert_eq!(status.as_deref(), Some("failed"));
        assert_eq!(error.as_deref(), Some("rate_limit"));
    }

    #[tokio::test]
    async fn full_observer_queue_preserves_final_usage_after_earlier_chunks_drain() {
        let probe = RouteRequestLogProbe::detached_test_probe();
        let mut tap = RequestLogResponseTap::new(probe.clone());
        let worker = tap.sender.clone().unwrap();
        let early = Bytes::from_static(b"data: {\"type\":\"response.created\",\"response\":{\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n");
        // 单线程运行时在第一次 await 前不会调度消费者。
        for _ in 0..REQUEST_LOG_TAP_QUEUE_CHUNKS {
            tap.observe(&early);
        }
        assert_eq!(tap.queue_budget.available_permits(), 0);
        tap.observe(&Bytes::from_static(b"data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":10,\"output_tokens\":7}}}\n\n"));
        tap.finish();
        tokio::time::timeout(Duration::from_secs(2), worker.closed())
            .await
            .unwrap();
        assert_eq!(probe.token_usage_for_test().total_tokens, Some(17));
    }

    #[test]
    fn only_sse_data_lines_contribute_metadata() {
        let wire = b"\xef\xbb\xbf: {\"model\":\"heartbeat\"}\r\nid: {\"usage\":{\"total_tokens\":100}}\r\ndata: {\"status\":\"failed\",\r\n: ping\r\ndata: \"error\":{\"code\":\"quota\"}}\r\n\r\n";
        for size in 1..=wire.len() {
            let probe = RouteRequestLogProbe::detached_test_probe();
            let mut reader = RequestLogMetadataProjector::default();
            for chunk in wire.chunks(size) {
                reader.observe(chunk, &probe, Instant::now()).unwrap();
            }
            assert_eq!(probe.upstream_response_model_for_test(), None);
            assert_eq!(probe.token_usage_for_test().total_tokens, None);
            let (status, error, _) = probe.projected_metadata_for_test();
            assert_eq!(status.as_deref(), Some("failed"));
            assert_eq!(error.as_deref(), Some("quota"));
        }
    }

    #[tokio::test]
    async fn incomplete_terminal_cannot_leave_preliminary_usage_in_a_full_queue() {
        let probe = RouteRequestLogProbe::detached_test_probe();
        let mut tap = RequestLogResponseTap::new(probe.clone());
        let worker = tap.sender.clone().unwrap();
        let early =
            Bytes::from_static(b"data: {\"response\":{\"usage\":{\"total_tokens\":1}}}\n\n");
        for _ in 0..REQUEST_LOG_TAP_QUEUE_CHUNKS {
            tap.observe(&early);
        }
        tap.observe(&Bytes::from_static(
            br#"data: {"type":"response.completed","response":{"usage":{"input_tokens":11"#,
        ));
        tokio::time::timeout(Duration::from_secs(2), worker.closed())
            .await
            .unwrap();
        assert_eq!(probe.token_usage_for_test().total_tokens, None);
        assert_eq!(
            probe.projected_metadata_for_test().2.as_deref(),
            Some("usage_projection_failed")
        );
    }

    #[test]
    fn live_speed_projects_chunked_unicode_without_counting_json_encoding() {
        let bodies = [
            "{\"type\":\"response.output_text.delta\",\"delta\":\"abcd中😀\\n\\\\\\\"\"}"
                .as_bytes()
                .to_vec(),
            br#"{"delta":"abcd\u4e2d\ud83d\ude00\n\\\"","type":"response.output_text.delta"}"#
                .to_vec(),
        ];
        for body in bodies {
            for chunk_size in 1..=17 {
                let probe = RouteRequestLogProbe::detached_test_probe();
                let mut projector = RequestLogMetadataProjector::default();
                for chunk in body.chunks(chunk_size) {
                    projector.observe(chunk, &probe, Instant::now()).unwrap();
                }
                assert_eq!(projector.event_delta_quarters, 15);
                assert!(projector.event_type_has_output_delta);
                assert!(projector.stack.is_empty());
            }
        }
    }

    #[test]
    fn live_speed_raw_sse_updates_only_for_delta_and_keeps_bounded_memory() {
        let controller = crate::route_request_log::RouteRequestLogController::with_root(
            std::path::PathBuf::new(),
        );
        let registry = controller.session_stats();
        let now = Instant::now();
        let probe = controller
            .begin(|producer| {
                producer.begin(crate::route_request_log::RouteRequestLogStart {
                    request_id: "raw-live",
                    started_at: now - Duration::from_secs(4),
                    request_protocol: crate::route_request_log::RequestProtocol::Sse,
                    request_kind: "responses",
                    requested_model: "model",
                    reasoning_effort: None,
                    thinking_budget_tokens: None,
                    codex_session_id: Some("raw-session"),
                    codex_session_is_parent: false,
                })
            })
            .unwrap();
        let mut projector = RequestLogMetadataProjector::default();
        projector
            .observe(
                br#"data: {"type":"response.created","response":{"usage":{"output_tokens":0}}}"#,
                &probe,
                now - Duration::from_secs(3),
            )
            .unwrap();
        assert_eq!(
            registry.snapshot("raw-session").unwrap().speed_state,
            Some("waiting")
        );
        let content = "x".repeat(256 * 1024);
        let event = format!(
            "data: {{\"delta\":\"{content}\",\"type\":\"response.output_text.delta\"}}\n\n"
        );
        for chunk in event.as_bytes().chunks(3) {
            projector
                .observe(chunk, &probe, now - Duration::from_secs(2))
                .unwrap();
        }
        let active = registry.snapshot("raw-session").unwrap();
        assert_eq!(active.speed_state, Some("streaming"));
        assert!(active.speed_is_estimate);
        assert!(active.output_tokens_per_second.unwrap() > 20_000.0);
        assert_eq!(active.output_tokens, None);
        assert!(projector.string.len() <= REQUEST_LOG_METADATA_STRING_BYTES);
        let repeated = format!(
            "data: {{\"type\":\"response.completed\",\"response\":{{\"output\":[{{\"text\":\"{content}\",\"delta\":\"ignored\"}}]}}}}\n\n"
        );
        projector
            .observe(repeated.as_bytes(), &probe, now - Duration::from_secs(1))
            .unwrap();
        assert_eq!(projector.event_delta_quarters, 0);
        assert!(!projector.event_type_has_output_delta);
        probe.finish_success();
        assert_eq!(registry.snapshot("raw-session").unwrap().speed_state, None);
    }

    #[test]
    fn upstream_reported_model_projects_from_chunked_sse() {
        const CASES: [(&[u8], &str); 3] = [
            (
                br#"data: {"type":"response.created","response":{"id":"resp_1","model":"gpt-5.1-codex"}}"#,
                "gpt-5.1-codex",
            ),
            (
                br#"data: {"id":"chatcmpl_1","model":"deepseek/deepseek-v4.1-flash","choices":[]}"#,
                "deepseek/deepseek-v4.1-flash",
            ),
            (
                br#"data: {"type":"message_start","message":{"id":"msg_1","model":"claude-sonnet-4-5"}}"#,
                "claude-sonnet-4-5",
            ),
        ];
        for (bytes, expected) in CASES {
            let probe = RouteRequestLogProbe::detached_test_probe();
            let mut projector = RequestLogMetadataProjector::default();
            for chunk in bytes.chunks(5) {
                projector.observe(chunk, &probe, Instant::now()).unwrap();
            }
            assert_eq!(
                probe.upstream_response_model_for_test().as_deref(),
                Some(expected)
            );
        }
    }

    #[test]
    fn upstream_reported_model_ignores_nested_and_repeated_values() {
        let probe = RouteRequestLogProbe::detached_test_probe();
        let mut projector = RequestLogMetadataProjector::default();
        for chunk in
            br#"data: {"type":"response.created","response":{"model":"gpt-5.1-codex","output":[{"model":"nested"}]}}"#
                .chunks(7)
        {
            projector.observe(chunk, &probe, Instant::now()).unwrap();
        }
        projector
            .observe(
                b"data: {\"type\":\"response.completed\",\"response\":{\"model\":\"other\"}}\n\n",
                &probe,
                Instant::now(),
            )
            .unwrap();
        assert_eq!(
            probe.upstream_response_model_for_test().as_deref(),
            Some("gpt-5.1-codex")
        );
    }

    #[test]
    fn service_tier_projects_chunked_long_sse_without_reading_nested_content() {
        let probe = RouteRequestLogProbe::detached_test_probe();
        let mut projector = RequestLogMetadataProjector::default();
        let content = "x".repeat(256 * 1024);
        let event = format!(
            "data: {{\"type\":\"response.completed\",\"response\":{{\"output\":[{{\"text\":\"{content}\",\"service_tier\":\"wrong\"}}],\"service_tier\":\"default\"}}}}\n\n"
        );
        for bytes in event.as_bytes().chunks(13) {
            projector.observe(bytes, &probe, Instant::now()).unwrap();
        }
        assert_eq!(probe.service_tier_for_test().as_deref(), Some("default"));
        projector
            .observe(
                b"data: {\"metadata\":{\"service_tier\":\"wrong\"}}\n\n",
                &probe,
                Instant::now(),
            )
            .unwrap();
        assert_eq!(probe.service_tier_for_test().as_deref(), Some("default"));
        for chunk in b"data: {\"usage\":{\"input_tokens_details\":{\"cache_write_tokens\":1500},\"cache_creation_input_tokens\":999}}\n\n".chunks(3) {
            projector.observe(chunk, &probe, Instant::now()).unwrap();
        }
        assert_eq!(
            probe.token_usage_for_test().cache_creation_input_tokens,
            Some(1500)
        );
        assert!(projector.string.len() <= REQUEST_LOG_METADATA_STRING_BYTES);
    }
}
