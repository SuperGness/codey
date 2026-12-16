use super::*;

/// Protocol-specific accumulation of one SSE `data:` payload. The frame
/// splitting, buffering and tail handling are shared by [`collect_sse_frames`]
/// and [`parse_sse_frames`]; only the payload interpretation differs between
/// Anthropic Messages and Chat Completions upstreams.
pub(crate) trait SseFrameAccumulator {
    const PROTOCOL_LABEL: &'static str;
    const READ_OPERATION: &'static str;
    const MAX_BUFFER_BYTES: usize = MAX_UPSTREAM_SSE_BUFFER_BYTES;
    fn ingest_frame(&mut self, data: &str, trailing: bool) -> Result<()>;
    fn finished(&self) -> bool;
}

pub(crate) fn sse_json_frame(data: &str, protocol: &str, trailing: bool) -> Result<Value> {
    serde_json::from_str::<Value>(data).with_context(|| {
        if trailing {
            format!("{protocol} SSE 末尾 data 不是有效 JSON")
        } else {
            format!("{protocol} SSE data 不是有效 JSON")
        }
    })
}

impl SseFrameAccumulator for AnthropicSseAccumulator {
    const PROTOCOL_LABEL: &'static str = "Anthropic Messages";
    const READ_OPERATION: &'static str = "读取 Anthropic Messages SSE 流失败";

    fn ingest_frame(&mut self, data: &str, trailing: bool) -> Result<()> {
        self.ingest(&sse_json_frame(data, Self::PROTOCOL_LABEL, trailing)?)
    }

    fn finished(&self) -> bool {
        self.stopped
    }
}

impl SseFrameAccumulator for ChatSseAccumulator {
    const PROTOCOL_LABEL: &'static str = "Chat Completions";
    const READ_OPERATION: &'static str = "读取 Chat Completions SSE 流失败";

    fn ingest_frame(&mut self, data: &str, trailing: bool) -> Result<()> {
        if data.trim() == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        self.ingest(&sse_json_frame(data, Self::PROTOCOL_LABEL, trailing)?)
    }

    fn finished(&self) -> bool {
        self.done
    }
}

/// Drain a buffered (non-streaming to the client) upstream SSE body into the
/// accumulator, stopping at the protocol's terminal frame.
pub(crate) async fn collect_sse_frames<A: SseFrameAccumulator>(
    prepared: &mut PreparedUpstreamResponse,
    accumulator: &mut A,
    probe: Option<&RouteRequestLogProbe>,
) -> Result<()> {
    prepared.retained.get_or_insert_with(Default::default);
    let mut frames = SseFrameBuffer::new(A::PROTOCOL_LABEL, A::MAX_BUFFER_BYTES);
    while let Some(chunk) = read_prepared_upstream_chunk(prepared, A::READ_OPERATION, probe).await?
    {
        let mut input = chunk.as_ref();
        while let Some(frame) = frames.next_frame(&mut input)? {
            let Some(data) = sse_frame_data(frame)? else {
                continue;
            };
            accumulator.ingest_frame(&data, false)?;
            if accumulator.finished() {
                return Ok(());
            }
        }
    }
    if let Some(data) = frames.tail_data()? {
        accumulator.ingest_frame(&data, true)?;
    }
    Ok(())
}

/// Parse an already fully-read SSE body.
pub(crate) fn parse_sse_frames<A: SseFrameAccumulator>(
    bytes: &[u8],
    accumulator: &mut A,
) -> Result<()> {
    if bytes.len() > MAX_UPSTREAM_RESPONSE_BYTES {
        anyhow::bail!("上游响应累计大小超过 Codey 安全上限");
    }
    let mut cursor = SseCursor::default();
    while let Some(range) = next_sse_frame_range(bytes, &mut cursor) {
        check_sse_frame_size(
            cursor.consumed - range.start,
            A::MAX_BUFFER_BYTES,
            A::PROTOCOL_LABEL,
        )?;
        let Some(data) = sse_frame_data(&bytes[range])? else {
            continue;
        };
        accumulator.ingest_frame(&data, false)?;
        if accumulator.finished() {
            return Ok(());
        }
    }
    let tail = &bytes[cursor.consumed..];
    check_sse_frame_size(tail.len(), A::MAX_BUFFER_BYTES, A::PROTOCOL_LABEL)?;
    if let Some(data) = sse_frame_data(tail)? {
        accumulator.ingest_frame(&data, true)?;
    }
    Ok(())
}

#[derive(serde::Deserialize)]
struct ResponsesEventKind<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
}

pub(crate) struct ResponsesSseRewriter<'a> {
    response_fix: Option<&'a NativeResponseFix>,
    normalize_failures: bool,
    validate_terminal: bool,
    terminal: bool,
    retry_advice: Option<&'a ResponseRetryAdvice>,
    rejected_reasoning_recorder: Option<&'a (dyn Fn(&str) + Send + Sync)>,
    buffer: Vec<u8>,
    cursor: SseCursor,
    forwarded: usize,
    budget: RetainedMemoryBudget,
}

fn is_passthrough_responses_sse_event(kind: &str) -> bool {
    matches!(
        kind,
        "response.output_text.delta"
            | "response.output_text.done"
            | "response.reasoning_text.delta"
            | "response.reasoning_text.done"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_summary_text.done"
            | "response.reasoning_summary_part.added"
            | "response.reasoning_summary_part.done"
            | "response.content_part.added"
            | "response.content_part.done"
            | "response.refusal.delta"
            | "response.refusal.done"
            | "response.function_call_arguments.delta"
            | "response.custom_tool_call_input.delta"
            | "response.rate_limits.updated"
            | "keepalive"
    )
}

fn is_terminal_responses_sse_event(kind: &str) -> bool {
    matches!(
        kind,
        "response.completed" | "response.failed" | "response.incomplete" | "error"
    )
}

impl<'a> ResponsesSseRewriter<'a> {
    pub(crate) fn new(
        response_fix: Option<&'a NativeResponseFix>,
        normalize_failures: bool,
        retry_advice: Option<&'a ResponseRetryAdvice>,
    ) -> Self {
        Self {
            response_fix,
            normalize_failures,
            validate_terminal: false,
            terminal: false,
            retry_advice,
            rejected_reasoning_recorder: None,
            buffer: Vec::new(),
            cursor: SseCursor::default(),
            forwarded: 0,
            budget: RetainedMemoryBudget::default(),
        }
    }

    pub(crate) fn with_terminal_validation(mut self) -> Self {
        self.validate_terminal = true;
        self
    }

    pub(crate) fn with_rejected_reasoning_recorder(
        mut self,
        recorder: &'a (dyn Fn(&str) + Send + Sync),
    ) -> Self {
        self.rejected_reasoning_recorder = Some(recorder);
        self
    }

    pub(crate) fn terminal(&self) -> bool {
        self.terminal
    }

    pub(crate) fn ensure_terminal(&self) -> Result<()> {
        if self.validate_terminal && !self.terminal {
            anyhow::bail!("Responses SSE 在终态事件前断开");
        }
        Ok(())
    }

    /// Single-pass SSE framing, terminal tracking and optional rewriting.
    /// When no buffered partial frame prefix exists and no frame in `chunk`
    /// requires rewriting, forwards `chunk` (or its complete prefix) zero-copy.
    pub(crate) fn push_bytes(&mut self, chunk: Bytes) -> Result<Option<Bytes>> {
        if self.buffer.is_empty() {
            if chunk.len() > MAX_UPSTREAM_RESPONSE_BYTES {
                anyhow::bail!("Responses SSE 单帧超过上限");
            }
            let mut cursor = SseCursor {
                consumed: 0,
                scanned: 0,
                started: self.cursor.started,
            };
            let mut forwarded = 0_usize;
            let mut rewritten: Option<Vec<u8>> = None;
            while let Some(frame) = take_next_sse_frame(&chunk, &mut cursor) {
                let original = &chunk[forwarded..cursor.consumed];
                let processed = self.process_frame(frame, original)?;
                match (&mut rewritten, processed) {
                    (None, Cow::Borrowed(_)) => {}
                    (None, Cow::Owned(bytes)) => {
                        let mut out = Vec::with_capacity(chunk.len());
                        out.extend_from_slice(&chunk[..forwarded]);
                        out.extend_from_slice(&bytes);
                        rewritten = Some(out);
                    }
                    (Some(out), Cow::Borrowed(bytes)) => out.extend_from_slice(bytes),
                    (Some(out), Cow::Owned(bytes)) => out.extend_from_slice(&bytes),
                }
                forwarded = cursor.consumed;
            }
            self.cursor.started = cursor.started;
            if forwarded == 0 {
                let size = chunk.len();
                self.budget.resize(size.max(self.buffer.capacity()))?;
                self.buffer.extend_from_slice(&chunk);
                self.cursor = cursor;
                self.forwarded = 0;
                return Ok(None);
            }
            if forwarded < chunk.len() {
                let tail = &chunk[forwarded..];
                self.budget.resize(tail.len().max(self.buffer.capacity()))?;
                self.buffer.extend_from_slice(tail);
                self.cursor.consumed = 0;
                self.cursor.scanned = cursor.scanned - forwarded;
                self.forwarded = 0;
            } else {
                self.cursor.consumed = 0;
                self.cursor.scanned = 0;
                self.forwarded = 0;
            }
            return Ok(Some(match rewritten {
                Some(out) => Bytes::from(out),
                None if forwarded == chunk.len() => chunk,
                None => chunk.slice(..forwarded),
            }));
        }

        let output = self.push(&chunk)?;
        Ok((!output.is_empty()).then(|| Bytes::from(output)))
    }

    pub(crate) fn push(&mut self, chunk: &[u8]) -> Result<Vec<u8>> {
        let size = self.buffer.len().saturating_add(chunk.len());
        if size > MAX_UPSTREAM_RESPONSE_BYTES {
            anyhow::bail!("Responses SSE 单帧超过上限");
        }
        self.budget.resize(size.max(self.buffer.capacity()))?;
        self.buffer.extend_from_slice(chunk);
        let mut output = Vec::new();
        let buffer = std::mem::take(&mut self.buffer);
        let result: Result<()> = (|| {
            while let Some(frame) = take_next_sse_frame(&buffer, &mut self.cursor) {
                let processed =
                    self.process_frame(frame, &buffer[self.forwarded..self.cursor.consumed])?;
                output.extend_from_slice(&processed);
                self.forwarded = self.cursor.consumed;
            }
            Ok(())
        })();
        self.buffer = buffer;
        result?;
        if self.forwarded > 0 {
            let consumed = self.cursor.consumed;
            compact_sse_buffer(&mut self.buffer, &mut self.cursor);
            self.forwarded -= consumed - self.cursor.consumed;
        }
        Ok(output)
    }

    pub(crate) fn finish_tail(&mut self) -> Result<Vec<u8>> {
        let buffer = std::mem::take(&mut self.buffer);
        let consumed = self.cursor.consumed;
        let forwarded = self.forwarded;
        self.cursor = SseCursor::default();
        self.forwarded = 0;
        let frame = &buffer[consumed..];
        let original = &buffer[forwarded..];
        if frame.iter().all(u8::is_ascii_whitespace) {
            return Ok(original.to_vec());
        }
        Ok(self.process_frame(frame, original)?.into_owned())
    }

    #[cfg(test)]
    pub(crate) fn finish(&mut self) -> Vec<u8> {
        self.finish_tail().unwrap_or_default()
    }

    fn process_frame<'b>(&mut self, frame: &[u8], original: &'b [u8]) -> Result<Cow<'b, [u8]>> {
        let passthrough = || Ok(Cow::Borrowed(original));
        let data = match sse_frame_data(frame) {
            Ok(Some(data)) => data,
            Ok(None) => return passthrough(),
            Err(error) => {
                if self.validate_terminal && !self.terminal {
                    return Err(error);
                }
                return passthrough();
            }
        };
        if data.trim() == "[DONE]" {
            if self.validate_terminal && !self.terminal {
                anyhow::bail!("Responses SSE 在终态事件前结束");
            }
            return passthrough();
        }
        let check_terminal = self.validate_terminal && !self.terminal;
        let observe_failures =
            self.normalize_failures || self.rejected_reasoning_recorder.is_some();
        if !check_terminal && !observe_failures && self.response_fix.is_none() {
            return passthrough();
        }
        // 仅重写时，已知无需改写的增量可以原样转发。校验终态时仍须解析整个对象，
        // 不能让合法的首字段掩盖后面的损坏数据或重复 type。
        if !check_terminal
            && let Some(rest) = data.strip_prefix(r#"{"type":""#)
            && let Some((kind, _)) = rest.split_once('"')
            && is_passthrough_responses_sse_event(kind)
        {
            return passthrough();
        }
        // Serde 也能从数组反序列化结构体。协议只接受对象，并且要检查 type 后的 JSON。
        if !data.trim_start().starts_with('{') {
            if check_terminal {
                anyhow::bail!("Responses SSE data 无效，请发送包含 type 的 JSON 对象");
            }
            return passthrough();
        }
        let event_kind = match serde_json::from_str::<ResponsesEventKind<'_>>(&data) {
            Ok(kind) => kind,
            Err(error) => {
                if check_terminal {
                    return Err(error).context("Responses SSE data 无效");
                }
                return passthrough();
            }
        };
        if check_terminal {
            self.terminal |= is_terminal_responses_sse_event(event_kind.kind.as_ref());
        }
        if !observe_failures && self.response_fix.is_none() {
            return passthrough();
        }
        if self.response_fix.is_none() {
            if !matches!(event_kind.kind.as_ref(), "error" | "response.failed") {
                return passthrough();
            }
        } else if is_passthrough_responses_sse_event(event_kind.kind.as_ref()) {
            return passthrough();
        }
        let Ok(mut event) = serde_json::from_str::<Value>(&data) else {
            return passthrough();
        };
        if let Some(recorder) = self.rejected_reasoning_recorder
            && let Some(item_id) = responses_event_rejected_reasoning_item(&event)
        {
            recorder(item_id);
        }
        let mut changed =
            self.normalize_failures && normalize_response_failure(&mut event, self.retry_advice);
        if let Some(fix) = self.response_fix {
            changed |= fix.apply(&mut event);
        }
        let Ok(text) = std::str::from_utf8(frame) else {
            return passthrough();
        };
        let failure = self.normalize_failures
            && event.get("type").and_then(Value::as_str) == Some("response.failed");
        changed |= failure
            && text.lines().any(|line| {
                line.strip_prefix("event:")
                    .is_some_and(|kind| kind.trim() != "response.failed")
            });
        if !changed {
            return passthrough();
        }
        let Ok(json) = serde_json::to_string(&event) else {
            return passthrough();
        };
        let newline: &[u8] = if original.windows(2).any(|bytes| bytes == b"\r\n") {
            b"\r\n"
        } else {
            b"\n"
        };
        let mut output = Vec::new();
        if original.starts_with(b"\xef\xbb\xbf") {
            output.extend_from_slice(b"\xef\xbb\xbf");
        }
        let mut wrote_data = false;
        for line in text.split_inclusive('\n') {
            let field = line.trim_end_matches(['\r', '\n']);
            if field.starts_with("data:") {
                if !wrote_data {
                    output.extend_from_slice(b"data: ");
                    output.extend_from_slice(json.as_bytes());
                    output.extend_from_slice(newline);
                    wrote_data = true;
                }
            } else if failure && field.starts_with("event:") {
                output.extend_from_slice(b"event: response.failed");
                output.extend_from_slice(newline);
            } else {
                output.extend_from_slice(line.as_bytes());
                if !line.ends_with('\n') {
                    output.extend_from_slice(newline);
                }
            }
        }
        output.extend_from_slice(newline);
        Ok(Cow::Owned(output))
    }
}

#[derive(Default)]
pub(crate) struct SseCursor {
    pub(crate) consumed: usize,
    pub(crate) scanned: usize,
    started: bool,
}

#[inline]
pub(crate) fn take_next_sse_frame<'a>(
    buffer: &'a [u8],
    cursor: &mut SseCursor,
) -> Option<&'a [u8]> {
    next_sse_frame_range(buffer, cursor).map(|range| &buffer[range])
}

#[inline(always)]
fn next_sse_frame_range(buffer: &[u8], cursor: &mut SseCursor) -> Option<std::ops::Range<usize>> {
    if !cursor.started {
        const BOM: &[u8] = b"\xef\xbb\xbf";
        if buffer.len() < BOM.len() && BOM.starts_with(buffer) {
            return None;
        }
        cursor.started = true;
        if buffer.starts_with(BOM) {
            cursor.consumed = BOM.len();
            cursor.scanned = BOM.len();
        }
    }
    // 字段行和空行可以分别使用 LF 或 CRLF。
    let mut index = cursor.scanned;
    while index < buffer.len() {
        let Some(relative) = memchr::memchr(b'\n', &buffer[index..]) else {
            break;
        };
        let newline = index + relative;
        let next = match &buffer[newline + 1..] {
            [b'\n', ..] => newline + 2,
            [b'\r', b'\n', ..] => newline + 3,
            // 只有末尾的 LF 或 LF CR 可能和下一块组成分隔符。
            [] | [b'\r'] => {
                cursor.scanned = newline;
                return None;
            }
            _ => {
                index = newline + 1;
                continue;
            }
        };
        let end = newline - usize::from(newline > cursor.consumed && buffer[newline - 1] == b'\r');
        let frame = cursor.consumed..end;
        cursor.consumed = next;
        cursor.scanned = next;
        return Some(frame);
    }
    cursor.scanned = buffer.len();
    None
}

fn check_sse_frame_size(size: usize, limit: usize, protocol: &str) -> Result<()> {
    if size > limit {
        anyhow::bail!("{protocol} SSE 单帧超过 Codey 安全上限（{limit} 字节），请拆分上游事件");
    }
    Ok(())
}

/// 按单帧剩余空间分批读取，计入结束空行，流开头的 BOM 不计入首帧。
pub(crate) struct SseFrameBuffer {
    bytes: Vec<u8>,
    cursor: SseCursor,
    protocol: &'static str,
    limit: usize,
    budget: Option<RetainedMemoryBudget>,
}

impl SseFrameBuffer {
    pub(crate) fn new(protocol: &'static str, limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            cursor: SseCursor::default(),
            protocol,
            limit,
            budget: None,
        }
    }

    pub(crate) fn with_budget(
        protocol: &'static str,
        limit: usize,
        budget: RetainedMemoryBudget,
    ) -> Self {
        Self {
            bytes: Vec::new(),
            cursor: SseCursor::default(),
            protocol,
            limit,
            budget: Some(budget),
        }
    }

    pub(crate) fn next_frame(&mut self, input: &mut &[u8]) -> Result<Option<&[u8]>> {
        loop {
            if let Some(range) = next_sse_frame_range(&self.bytes, &mut self.cursor) {
                return Ok(Some(&self.bytes[range]));
            }
            if input.is_empty() {
                return Ok(None);
            }
            compact_sse_buffer(&mut self.bytes, &mut self.cursor);
            let pending = self.bytes.len() - self.cursor.consumed;
            check_sse_frame_size(pending + 1, self.limit, self.protocol)?;
            let (part, rest) = input.split_at(input.len().min(self.limit - pending));
            if let Some(budget) = &mut self.budget {
                budget.resize(
                    self.bytes
                        .len()
                        .saturating_add(part.len())
                        .max(self.bytes.capacity()),
                )?;
            }
            self.bytes.extend_from_slice(part);
            if let Some(budget) = &mut self.budget {
                budget.resize(self.bytes.len().max(self.bytes.capacity()))?;
            }
            *input = rest;
        }
    }

    pub(crate) fn tail_data(&self) -> Result<Option<Cow<'_, str>>> {
        sse_frame_data(&self.bytes[self.cursor.consumed..])
    }
}

pub(crate) fn compact_sse_buffer(buffer: &mut Vec<u8>, cursor: &mut SseCursor) {
    if cursor.consumed == 0 {
        return;
    }
    if cursor.consumed == buffer.len() {
        buffer.clear();
        if buffer.capacity() > 64 * 1024 {
            buffer.shrink_to(64 * 1024);
        }
        cursor.consumed = 0;
        cursor.scanned = 0;
        return;
    }
    if cursor.consumed >= 64 * 1024 || cursor.consumed.saturating_mul(2) >= buffer.len() {
        buffer.drain(..cursor.consumed);
        cursor.scanned -= cursor.consumed;
        cursor.consumed = 0;
    }
}

pub(crate) fn sse_frame_data(frame: &[u8]) -> Result<Option<Cow<'_, str>>> {
    let frame = std::str::from_utf8(frame).context("上游 SSE 不是 UTF-8")?;
    if let Some(data) = frame.strip_prefix("data:")
        && memchr::memchr(b'\n', data.as_bytes()).is_none()
    {
        return Ok(Some(Cow::Borrowed(
            data.trim_end_matches('\r').trim_start(),
        )));
    }
    let mut data = frame
        .lines()
        .filter_map(|line| line.trim_end_matches('\r').strip_prefix("data:"))
        .map(str::trim_start);
    let Some(first) = data.next() else {
        return Ok(None);
    };
    let Some(second) = data.next() else {
        return Ok(Some(Cow::Borrowed(first)));
    };
    let mut joined = String::with_capacity(first.len() + second.len() + 1);
    joined.push_str(first);
    joined.push('\n');
    joined.push_str(second);
    for line in data {
        joined.push('\n');
        joined.push_str(line);
    }
    Ok(Some(Cow::Owned(joined)))
}

pub(crate) fn current_unix_timestamp() -> i64 {
    crate::fs_util::timestamp_secs() as i64
}

#[cfg(test)]
#[path = "sse_perf_tests.rs"]
mod perf_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_type_borrows_plain_json_and_decodes_escaped_json() {
        let plain: ResponsesEventKind<'_> =
            serde_json::from_str(r#"{"type":"response.completed"}"#).unwrap();
        assert!(matches!(plain.kind, Cow::Borrowed("response.completed")));
        let escaped: ResponsesEventKind<'_> =
            serde_json::from_str(r#"{"type":"response.\u0063ompleted"}"#).unwrap();
        assert!(matches!(escaped.kind, Cow::Owned(ref kind) if kind == "response.completed"));
    }

    fn rewrite_validated_chunks(
        input: &[u8],
        chunk_size: usize,
        normalize: bool,
    ) -> Result<Vec<u8>> {
        let mut rewriter =
            ResponsesSseRewriter::new(None, normalize, None).with_terminal_validation();
        let mut output = Vec::new();
        for chunk in input.chunks(chunk_size) {
            if let Some(forwarded) = rewriter.push_bytes(Bytes::copy_from_slice(chunk))? {
                output.extend_from_slice(&forwarded);
            }
        }
        output.extend_from_slice(&rewriter.finish_tail()?);
        rewriter.ensure_terminal()?;
        assert!(rewriter.terminal());
        Ok(output)
    }

    #[test]
    fn native_terminal_accepts_escaped_event_types_across_chunk_boundaries() {
        let input = b"data: {\"type\":\"response.output_text.\\u0064elta\",\"delta\":\"hello\"}\n\ndata: {\"type\":\"response.\\u0063ompleted\"}\n\n";
        for chunk_size in 1..=input.len() {
            assert_eq!(
                rewrite_validated_chunks(input, chunk_size, true).unwrap(),
                input
            );
            let mut rewriter =
                ResponsesSseRewriter::new(None, true, None).with_terminal_validation();
            let mut pushed = Vec::new();
            for chunk in input.chunks(chunk_size) {
                pushed.extend_from_slice(&rewriter.push(chunk).unwrap());
            }
            pushed.extend_from_slice(&rewriter.finish_tail().unwrap());
            rewriter.ensure_terminal().unwrap();
            assert!(rewriter.terminal());
            assert_eq!(pushed, input);
        }
        for data in [
            r#"{}"#,
            r#"{"type":null}"#,
            r#"{"type":1}"#,
            r#"{"type":[]}"#,
        ] {
            let frame = format!("data: {data}\n\n");
            let mut rewriter =
                ResponsesSseRewriter::new(None, true, None).with_terminal_validation();
            assert!(
                rewriter
                    .push_bytes(Bytes::copy_from_slice(frame.as_bytes()))
                    .is_err()
            );
            let mut rewriter =
                ResponsesSseRewriter::new(None, true, None).with_terminal_validation();
            assert!(rewriter.push(frame.as_bytes()).is_err());
        }
    }

    fn rewrite_chunks(input: &[u8], chunk_size: usize, normalize: bool) -> Vec<u8> {
        let mut rewriter = ResponsesSseRewriter::new(None, normalize, None);
        let mut output = Vec::new();
        for chunk in input.chunks(chunk_size) {
            output.extend(rewriter.push(chunk).unwrap());
        }
        output.extend(rewriter.finish());
        output
    }

    fn rewritten_event(bytes: &[u8]) -> Value {
        let mut cursor = SseCursor::default();
        let frame = take_next_sse_frame(bytes, &mut cursor).unwrap();
        serde_json::from_str(&sse_frame_data(frame).unwrap().unwrap()).unwrap()
    }

    #[test]
    fn responses_rewriter_preserves_normal_frame_bytes_and_eof_tail() {
        let input = b"\xef\xbb\xbf: keep-alive\r\n\r\nid: one\r\nevent: response.created\r\ndata: {\"type\":\"response.created\",\r\ndata: \"response\":{\"id\":\"resp\"}}\r\n\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\ndata: {\"type\":\"response.completed\"}\n\n \r\n";
        for chunk_size in 1..=input.len() {
            assert_eq!(
                rewrite_chunks(input, chunk_size, true),
                input,
                "chunk size {chunk_size}"
            );
        }
        let tail = b"\xef\xbb\xbfdata: {\"type\":\"response.completed\"}";
        for chunk_size in 1..=tail.len() {
            assert_eq!(
                rewrite_chunks(tail, chunk_size, true),
                tail,
                "tail chunk size {chunk_size}"
            );
        }
    }

    #[test]
    fn responses_rewriter_normalizes_bare_errors_and_preserves_sse_fields() {
        let input = b"\xef\xbb\xbfid: last\r\nevent: error\r\n: diagnostic\r\nretry: 2000\r\ndata: {\"type\":\"error\",\r\ndata: \"error\":{\"code\":\"authentication_error\",\"message\":\"bad key\"}}\r\n\r\n";
        for chunk_size in 1..=input.len() {
            let output = rewrite_chunks(input, chunk_size, true);
            let text = std::str::from_utf8(&output).unwrap();
            assert!(output.starts_with(b"\xef\xbb\xbfid: last\r\n"));
            assert!(text.contains("event: response.failed\r\n: diagnostic\r\nretry: 2000\r\n"));
            assert!(output.ends_with(b"\r\n\r\n"));
            assert!(!text.contains("event: error"));
            let event = rewritten_event(&output);
            assert_eq!(event["type"], "response.failed");
            assert_eq!(event["response"]["error"]["code"], "invalid_prompt");
            assert_eq!(
                event["response"]["error"]["codey"]["originalCode"],
                "authentication_error"
            );
            assert_eq!(event["response"]["error"]["message"], "bad key");
            assert_eq!(
                rewrite_validated_chunks(&output, chunk_size.min(output.len()), false).unwrap(),
                output
            );
        }
    }

    #[test]
    fn responses_rewriter_normalizes_failure_tail_and_preserves_response_fields() {
        let input = b"event: response.failed\ndata: {\"type\":\"response.failed\",\"sequence_number\":3,\"response\":{\"id\":\"resp_upstream\",\"status\":\"failed\",\"error\":{\"code\":\"insufficient_quota\",\"message\":\"no credit\"}}}";
        let output = rewrite_validated_chunks(input, 1, true).unwrap();
        let event = rewritten_event(&output);
        assert_eq!(event["sequence_number"], 3);
        assert_eq!(event["response"]["id"], "resp_upstream");
        assert_eq!(event["response"]["error"]["code"], "insufficient_quota");
        assert_eq!(rewrite_validated_chunks(&output, 1, false).unwrap(), output);
    }

    #[test]
    fn responses_rewriter_is_idempotent_and_keeps_failure_event_headers_consistent() {
        let input = b"event: error\ndata: {\"type\":\"error\",\"error\":{\"code\":\"invalid_request_error\",\"message\":\"invalid\"}}\n\n";
        let output = rewrite_chunks(input, 1, true);
        assert_eq!(rewrite_chunks(&output, 1, true), output);
        let wrong_header = String::from_utf8(output.clone()).unwrap().replacen(
            "event: response.failed",
            "event: error",
            1,
        );
        assert_eq!(rewrite_chunks(wrong_header.as_bytes(), 1, true), output);
        let fix = NativeResponseFix::from(XaiResponseFix::default());
        let mut rewriter = ResponsesSseRewriter::new(Some(&fix), true, None);
        let event = rewritten_event(&rewriter.push(input).unwrap());
        assert_eq!(event["response"]["error"]["code"], "invalid_prompt");
    }

    #[test]
    fn responses_rewriter_applies_retry_after_to_failure_only() {
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", HeaderValue::from_static("2"));
        let advice = ResponseRetryAdvice::from_headers(&headers).unwrap();
        let mut rewriter = ResponsesSseRewriter::new(None, true, Some(&advice));
        let normal = b"data: {\"type\":\"response.created\"}\n\n";
        assert_eq!(rewriter.push(normal).unwrap(), normal);
        let error = b"event: error\ndata: {\"type\":\"error\",\"error\":{\"code\":\"server_error\",\"message\":\"busy\"}}\n\n";
        let event = rewritten_event(&rewriter.push(error).unwrap());
        let error = &event["response"]["error"];
        assert_eq!(error["code"], "rate_limit_exceeded");
        let delay = error["codey"]["retryAfterMs"].as_u64().unwrap();
        assert!(delay <= 2000);
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .starts_with("Please try again in ")
        );
        assert!(error["message"].as_str().unwrap().ends_with("s. busy"));
    }

    #[test]
    fn responses_rewriter_leaves_non_responses_errors_unchanged() {
        let input = b"event: error\r\nid: image\r\ndata: {\"type\":\"error\",\"error\":{\"code\":\"invalid_request_error\"}}\r\n\r\n";
        for chunk_size in 1..=input.len() {
            assert_eq!(rewrite_chunks(input, chunk_size, false), input);
        }
    }

    #[test]
    fn responses_rewriter_does_not_hide_missing_or_invalid_terminal_events() {
        for (input, expected_error) in [
            (
                b"data: {\"type\":\"response.created\"}\n\n".as_slice(),
                "终态事件前断开",
            ),
            (b"data: [DONE]\n\n".as_slice(), "终态事件前结束"),
            (b"data: malformed\n\n".as_slice(), "Responses SSE data 无效"),
        ] {
            let output = rewrite_chunks(input, 1, true);
            assert_eq!(output, input);
            let error = rewrite_validated_chunks(&output, 1, true).unwrap_err();
            assert!(
                format!("{error:#}").contains(expected_error),
                "unexpected error for {:?}: {error:#}",
                std::str::from_utf8(input)
            );
        }
    }

    #[test]
    fn bom_is_removed_once_even_across_chunks_and_buffer_compaction() {
        let input = b"\xef\xbb\xbfdata: first\n\ndata: second\r\n\r\n\xef\xbb\xbfdata: ignored\n\n";
        for chunk_size in 1..=input.len() {
            let mut buffer = Vec::new();
            let mut cursor = SseCursor::default();
            let mut data = Vec::new();
            for chunk in input.chunks(chunk_size) {
                compact_sse_buffer(&mut buffer, &mut cursor);
                buffer.extend_from_slice(chunk);
                while let Some(frame) = take_next_sse_frame(&buffer, &mut cursor) {
                    if let Some(value) = sse_frame_data(frame).unwrap() {
                        data.push(value.into_owned());
                    }
                }
            }
            assert_eq!(data, ["first", "second"], "chunk size {chunk_size}");
        }
        let mut cursor = SseCursor::default();
        let tail = b"\xef\xbb\xbfdata: tail";
        assert!(take_next_sse_frame(tail, &mut cursor).is_none());
        assert_eq!(
            sse_frame_data(&tail[cursor.consumed..]).unwrap().as_deref(),
            Some("tail")
        );
    }

    #[test]
    fn sse_mixed_line_endings_preserve_tool_arguments_and_terminal_across_splits() {
        for sep in ["\n\r\n", "\r\n\n", "\n\n", "\r\n\r\n"] {
            let input = format!(
                "data: {{\"type\":\"response.function_call_arguments.delta\",\"delta\":\"中文\"}}{sep}data: {{\"type\":\"response.completed\"}}{sep}"
            );
            for size in 1..=input.len() {
                assert_eq!(
                    rewrite_validated_chunks(input.as_bytes(), size, true).unwrap(),
                    input.as_bytes(),
                    "delimiter={sep:?} chunk={size}"
                );
            }
        }
    }

    #[test]
    fn sse_invalid_deltas_cannot_be_hidden_by_a_valid_terminal() {
        for invalid in [
            r#"{"type":"response.output_text.delta","delta":}"#,
            r#"{"type":"response.function_call_arguments.delta","delta":"\q"}"#,
            r#"{"type":"response.output_text.delta","type":"response.failed"}"#,
            r#"["response.completed"]"#,
        ] {
            let input = format!("data: {invalid}\n\ndata: {{\"type\":\"response.completed\"}}\n\n");
            for size in [1, 7, input.len()] {
                let error = rewrite_validated_chunks(input.as_bytes(), size, true).unwrap_err();
                assert!(
                    error.to_string().contains("Responses SSE data 无效"),
                    "{error:#}"
                );
                for normalize in [false, true] {
                    assert_eq!(
                        rewrite_chunks(input.as_bytes(), size, normalize),
                        input.as_bytes()
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn sse_frame_limit_is_independent_of_network_chunk_boundaries() {
        async fn collect(body: &str, size: usize) -> Result<Value> {
            let response = tokio_tungstenite::tungstenite::http::Response::builder()
                .header("content-type", "text/event-stream")
                .body(reqwest::Body::from(""))
                .unwrap()
                .into();
            let mut prepared = prepare_upstream_response(response, "test", None).await?;
            prepared.prefix = body
                .as_bytes()
                .chunks(size)
                .map(Bytes::copy_from_slice)
                .collect();
            collect_chat_completion_sse(&mut prepared, "model", None).await
        }
        let limit = MAX_UPSTREAM_SSE_BUFFER_BYTES;
        let end = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";
        for (prefix, terminator) in [("", "\n\n"), ("\u{feff}", "\r\n\r\n")] {
            let exact = format!(
                "{prefix}:{}{terminator}{end}",
                "x".repeat(limit - 1 - terminator.len())
            );
            let parsed = parse_chat_completion_sse_bytes(exact.as_bytes(), "model").unwrap();
            assert_eq!(parsed["choices"][0]["message"]["content"], "ok");
            for size in [8191, prefix.len() + limit - 1, exact.len()] {
                assert_eq!(
                    collect(&exact, size).await.unwrap()["choices"][0]["message"]["content"],
                    "ok"
                );
            }
        }
        for terminator in ["\n\n", ""] {
            let large = format!(":{}{terminator}", "x".repeat(limit - terminator.len()));
            let error = parse_chat_completion_sse_bytes(large.as_bytes(), "model").unwrap_err();
            assert!(error.to_string().contains("单帧超过"), "{error:#}");
            for size in [8191, limit - 1, large.len()] {
                let error = collect(&large, size).await.unwrap_err();
                assert!(error.to_string().contains("单帧超过"), "{error:#}");
            }
        }
    }

    #[test]
    fn sse_delimiters_keep_the_earlier_frame_boundary() {
        let input = b"data: one\r\n\r\ndata: two\n\n";
        let mut cursor = SseCursor::default();
        let first = take_next_sse_frame(input, &mut cursor).unwrap();
        assert_eq!(sse_frame_data(first).unwrap().as_deref(), Some("one"));
        let second = take_next_sse_frame(input, &mut cursor).unwrap();
        assert_eq!(sse_frame_data(second).unwrap().as_deref(), Some("two"));
        assert!(take_next_sse_frame(input, &mut cursor).is_none());
    }

    #[test]
    fn responses_rewriter_skips_delta_frames_while_applying_response_fix_to_function_calls() {
        let fix = NativeResponseFix::from(XaiResponseFix::default());
        let mut rewriter = ResponsesSseRewriter::new(Some(&fix), true, None);
        let delta =
            b": keep\ndata: { \"type\" : \"response.output_text.delta\" , \"delta\" : \"hi\" }\n\n";
        assert_eq!(rewriter.push(delta).unwrap(), delta);

        let fn_done = b"data: {\"type\":\"response.function_call_arguments.done\",\"name\":\"tool\",\"arguments\":\"{\\\"n\\\":1.0}\"}\n\n";
        let rewritten = rewriter.push(fn_done).unwrap();
        let event = rewritten_event(&rewritten);
        assert_eq!(event["type"], "response.function_call_arguments.done");
        assert_eq!(event["arguments"], "{\"n\":1}");
    }

    #[test]
    fn responses_rewriter_records_rejected_reasoning_before_failure_normalization() {
        let recorded = Mutex::new(Vec::<String>::new());
        let record_cb = |id: &str| {
            recorded.lock().unwrap().push(id.to_string());
        };
        let mut rewriter = ResponsesSseRewriter::new(None, true, None)
            .with_terminal_validation()
            .with_rejected_reasoning_recorder(&record_cb);
        let frame = b"event: error\ndata: {\"type\":\"error\",\"status\":400,\"error\":{\"code\":\"invalid_encrypted_content\",\"message\":\"The encrypted content for item rs_sse_unit_01 could not be verified.\"}}\n\n";
        let rewritten = rewriter.push(frame).unwrap();
        let event = rewritten_event(&rewritten);
        assert_eq!(event["type"], "response.failed");
        assert_eq!(event["response"]["error"]["code"], "invalid_prompt");
        assert_eq!(
            recorded.lock().unwrap().as_slice(),
            &["rs_sse_unit_01".to_string()]
        );
    }
}
