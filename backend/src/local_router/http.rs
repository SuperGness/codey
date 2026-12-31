use super::*;

#[derive(Debug)]
pub(crate) struct HttpRequest {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
    pub(crate) _body_budget_permit: Option<OwnedSemaphorePermit>,
}

#[derive(Debug)]
pub(crate) struct PendingHttpRequest {
    pub(crate) request: HttpRequest,
    pub(crate) content_length: usize,
}

#[cfg(test)]
pub(crate) async fn read_http_request<R>(stream: &mut R) -> Result<HttpRequest>
where
    R: tokio::io::AsyncRead + Unpin,
{
    read_http_request_with_budget(stream, None).await
}

#[derive(Debug)]
pub(crate) struct RequestBodyBudgetUnavailable;

impl std::fmt::Display for RequestBodyBudgetUnavailable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Codey 本地路由请求缓冲预算不足")
    }
}

impl std::error::Error for RequestBodyBudgetUnavailable {}

#[derive(Debug)]
pub(crate) struct RequestBodyTooLarge {
    pub(crate) bytes: usize,
    pub(crate) decoded: bool,
}

impl std::fmt::Display for RequestBodyTooLarge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{}请求体超过 Codey 本地路由的 {} MiB 上限，请减少图片、附件或对话上下文后重试",
            if self.decoded {
                "解压后的 Responses "
            } else {
                "HTTP "
            },
            MAX_REQUEST_BYTES / (1024 * 1024)
        )
    }
}

impl std::error::Error for RequestBodyTooLarge {}

#[derive(Debug)]
pub(crate) struct UnsupportedRequestContentEncoding;

impl std::fmt::Display for UnsupportedRequestContentEncoding {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Responses 请求体仅支持 identity 或 zstd Content-Encoding")
    }
}

impl std::error::Error for UnsupportedRequestContentEncoding {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResponsesRequestBodyEncoding {
    Identity,
    Zstd,
}

#[cfg(test)]
pub(crate) async fn read_http_request_with_budget<R>(
    stream: &mut R,
    body_budget: Option<&Arc<Semaphore>>,
) -> Result<HttpRequest>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let pending = read_http_request_head(stream).await?;
    read_http_request_body_with_budget(stream, pending, body_budget).await
}

pub(crate) async fn read_http_request_head<R>(stream: &mut R) -> Result<PendingHttpRequest>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut buffer = Vec::new();
    let header_end = loop {
        let mut chunk = [0_u8; 4096];
        let read = stream
            .read(&mut chunk)
            .await
            .context("读取 Codey 本地路由请求失败")?;
        if read == 0 {
            anyhow::bail!("请求在 HTTP 头读取完成前断开");
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(index) = find_header_end(&buffer) {
            if index > MAX_HEADER_BYTES {
                anyhow::bail!("HTTP 请求头超过 Codey 本地路由安全上限");
            }
            break index;
        }
        // Keep at most the three bytes that may be the beginning of the
        // terminating CRLFCRLF sequence beyond the header byte limit. A read
        // may also contain body bytes, which must not count as header bytes.
        if buffer.len() > MAX_HEADER_BYTES.saturating_add(3) {
            anyhow::bail!("HTTP 请求头超过 Codey 本地路由安全上限");
        }
    };
    let header_text = std::str::from_utf8(&buffer[..header_end]).context("HTTP 头不是 UTF-8")?;
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut request_parts = request_line.split(' ');
    let method = request_parts
        .next()
        .ok_or_else(|| anyhow::anyhow!("HTTP 请求缺少方法"))?;
    let raw_path = request_parts
        .next()
        .ok_or_else(|| anyhow::anyhow!("HTTP 请求缺少路径"))?;
    let version = request_parts
        .next()
        .ok_or_else(|| anyhow::anyhow!("HTTP 请求缺少版本"))?;
    anyhow::ensure!(request_parts.next().is_none(), "HTTP 请求行包含多余字段");
    anyhow::ensure!(is_http_token(method), "HTTP 请求方法无效");
    anyhow::ensure!(
        !raw_path.is_empty() && raw_path.bytes().all(|byte| (0x21..=0x7e).contains(&byte)),
        "HTTP 请求路径无效"
    );
    anyhow::ensure!(
        matches!(version, "HTTP/1.0" | "HTTP/1.1"),
        "HTTP 版本不受支持"
    );
    let path = raw_path.split('?').next().unwrap_or(raw_path).to_string();
    let mut headers = Vec::new();
    let mut content_length = 0_usize;
    let mut saw_content_length = false;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (raw_name, raw_value) = line
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("HTTP 头字段格式无效"))?;
        anyhow::ensure!(is_http_token(raw_name), "HTTP 头字段名无效");
        let value = raw_value.trim_matches(|ch| matches!(ch, ' ' | '\t'));
        anyhow::ensure!(is_http_header_value(value), "HTTP 头字段值无效");
        if raw_name.eq_ignore_ascii_case("content-length") {
            anyhow::ensure!(
                !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()),
                "HTTP Content-Length 无效"
            );
            let parsed = value.parse::<usize>().context("HTTP Content-Length 无效")?;
            if saw_content_length && parsed != content_length {
                anyhow::bail!("HTTP 请求包含冲突的 Content-Length");
            }
            saw_content_length = true;
            content_length = parsed;
        }
        if raw_name.eq_ignore_ascii_case("transfer-encoding")
            && !value.eq_ignore_ascii_case("identity")
        {
            anyhow::bail!("Codey 本地路由不接受分块请求体");
        }
        headers.push((raw_name.to_string(), value.to_string()));
    }
    if content_length > MAX_REQUEST_BYTES {
        return Err(RequestBodyTooLarge {
            bytes: content_length,
            decoded: false,
        }
        .into());
    }
    let body_start = header_end + 4;
    let buffered_body = buffer.get(body_start..).unwrap_or_default();
    let mut body = Vec::with_capacity(buffered_body.len().min(content_length));
    body.extend_from_slice(&buffered_body[..buffered_body.len().min(content_length)]);
    Ok(PendingHttpRequest {
        request: HttpRequest {
            method: method.to_string(),
            path,
            headers,
            body,
            _body_budget_permit: None,
        },
        content_length,
    })
}

pub(crate) async fn read_http_request_body_with_budget<R>(
    stream: &mut R,
    mut pending: PendingHttpRequest,
    body_budget: Option<&Arc<Semaphore>>,
) -> Result<HttpRequest>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let body_budget_permit = body_budget
        .map(|body_budget| acquire_request_body_budget(body_budget, pending.content_length))
        .transpose()?
        .flatten();
    pending.request._body_budget_permit = body_budget_permit;
    // `content_length` is already bounded by MAX_REQUEST_BYTES and covered by
    // the budget permit, so one reservation replaces repeated Vec doubling.
    pending.request.body.reserve_exact(
        pending
            .content_length
            .saturating_sub(pending.request.body.len()),
    );
    let mut chunk = [0_u8; 8192];
    while pending.request.body.len() < pending.content_length {
        let remaining = pending.content_length - pending.request.body.len();
        let read_length = remaining.min(chunk.len());
        let read = stream
            .read(&mut chunk[..read_length])
            .await
            .context("读取 Codey 本地路由请求体失败")?;
        if read == 0 {
            anyhow::bail!("请求体读取完成前连接断开");
        }
        pending.request.body.extend_from_slice(&chunk[..read]);
    }
    pending.request.body.truncate(pending.content_length);
    Ok(pending.request)
}

pub(crate) fn responses_request_body_encoding(
    request: &HttpRequest,
) -> Result<ResponsesRequestBodyEncoding> {
    let mut encoding = None;
    for (name, value) in &request.headers {
        if !name.eq_ignore_ascii_case(CONTENT_ENCODING.as_str()) {
            continue;
        }
        for token in value.split(',') {
            let token = token.trim();
            if token.is_empty() || encoding.replace(token).is_some() {
                return Err(anyhow::Error::new(UnsupportedRequestContentEncoding));
            }
        }
    }
    match encoding {
        None => Ok(ResponsesRequestBodyEncoding::Identity),
        Some(encoding) if encoding.eq_ignore_ascii_case("identity") => {
            Ok(ResponsesRequestBodyEncoding::Identity)
        }
        Some(encoding) if encoding.eq_ignore_ascii_case("zstd") => {
            Ok(ResponsesRequestBodyEncoding::Zstd)
        }
        Some(_) => Err(anyhow::Error::new(UnsupportedRequestContentEncoding)),
    }
}

pub(crate) async fn decode_responses_request_body(
    request: &mut HttpRequest,
    body_budget: &Arc<Semaphore>,
) -> Result<Vec<u8>> {
    let encoding = responses_request_body_encoding(request)?;
    request
        .headers
        .retain(|(name, _)| !name.eq_ignore_ascii_case(CONTENT_ENCODING.as_str()));
    let encoded = std::mem::take(&mut request.body);
    if encoding == ResponsesRequestBodyEncoding::Identity {
        return Ok(encoded);
    }

    let permit = request._body_budget_permit.take();
    let body_budget = Arc::clone(body_budget);
    let (decoded, permit) = tokio::task::spawn_blocking(move || {
        decode_zstd_request_body(encoded, &body_budget, permit)
    })
    .await
    .context("等待 Responses zstd 请求体解压任务失败")??;
    request._body_budget_permit = permit;
    Ok(decoded)
}

pub(crate) async fn parse_responses_request_body(
    encoded: Vec<u8>,
    permit: Option<OwnedSemaphorePermit>,
) -> Result<(
    Vec<u8>,
    serde_json::Result<Value>,
    Option<OwnedSemaphorePermit>,
)> {
    if encoded.len() < REQUEST_JSON_OFFLOAD_BYTES {
        let parsed = serde_json::from_slice(&encoded);
        return Ok((encoded, parsed, permit));
    }
    tokio::task::spawn_blocking(move || {
        let parsed = serde_json::from_slice(&encoded);
        (encoded, parsed, permit)
    })
    .await
    .context("等待大型 Responses JSON 解析任务失败")
}

pub(crate) fn decode_zstd_request_body(
    encoded: Vec<u8>,
    body_budget: &Arc<Semaphore>,
    mut permit: Option<OwnedSemaphorePermit>,
) -> Result<(Vec<u8>, Option<OwnedSemaphorePermit>)> {
    use zstd::stream::raw::Operation as _;

    thread_local! {
        static ZSTD_DECODER: std::cell::RefCell<Option<zstd::stream::raw::Decoder<'static>>> =
            const { std::cell::RefCell::new(None) };
    }
    // Keep the permit inside the blocking task until its buffers are dropped,
    // even if the caller cancels its JoinHandle.
    let encoded_capacity = encoded.capacity();
    grow_request_body_budget(&mut permit, body_budget, encoded_capacity)?;
    let initial_capacity = match zstd::zstd_safe::get_frame_content_size(&encoded) {
        Ok(Some(size)) if size as usize > MAX_REQUEST_BYTES => {
            return Err(RequestBodyTooLarge {
                bytes: size as usize,
                decoded: true,
            }
            .into());
        }
        Ok(Some(size)) => (size as usize).min(MAX_REQUEST_BYTES),
        _ => encoded.len().saturating_mul(2).min(MAX_REQUEST_BYTES),
    };
    let mut decoded = Vec::new();
    if initial_capacity > 0 {
        grow_request_body_budget(
            &mut permit,
            body_budget,
            encoded_capacity.max(initial_capacity),
        )?;
        decoded
            .try_reserve_exact(initial_capacity)
            .context("分配 Responses 请求体解压缓冲失败")?;
    }
    ZSTD_DECODER.with(|cell| -> Result<()> {
        let mut slot = cell.borrow_mut();
        let decoder = match slot.as_mut() {
            Some(decoder) => {
                decoder
                    .reinit()
                    .context("重置 Responses zstd 请求体解码器失败")?;
                decoder
            }
            None => {
                let mut created = zstd::stream::raw::Decoder::new()
                    .context("初始化 Responses zstd 请求体解码器失败")?;
                // The output limit does not require a larger zstd history window.
                created
                    .set_parameter(zstd::zstd_safe::DParameter::WindowLogMax(25))
                    .context("限制 Responses zstd 请求体解压窗口失败")?;
                slot.insert(created)
            }
        };
        if encoded.is_empty() {
            return Ok(());
        }
        let mut input_offset = 0_usize;
        let mut chunk = [0_u8; 8192];
        loop {
            let mut in_buf = zstd::stream::raw::InBuffer::around(&encoded[input_offset..]);
            let read_limit = chunk.len().min(MAX_REQUEST_BYTES + 1 - decoded.len());
            let mut out_buf = zstd::stream::raw::OutBuffer::around(&mut chunk[..read_limit]);
            let remaining = decoder
                .run(&mut in_buf, &mut out_buf)
                .context("解压 Responses zstd 请求体失败")?;
            let consumed = in_buf.pos();
            let written = out_buf.pos();
            input_offset += consumed;
            if written > 0 {
                let required = decoded.len() + written;
                if required > MAX_REQUEST_BYTES {
                    return Err(RequestBodyTooLarge {
                        bytes: required,
                        decoded: true,
                    }
                    .into());
                }
                if required > decoded.capacity() {
                    let capacity = required
                        .max(decoded.capacity().saturating_mul(2))
                        .min(MAX_REQUEST_BYTES);
                    grow_request_body_budget(
                        &mut permit,
                        body_budget,
                        encoded_capacity.max(capacity),
                    )?;
                    decoded
                        .try_reserve_exact(capacity - decoded.len())
                        .context("分配 Responses 请求体解压缓冲失败")?;
                }
                decoded.extend_from_slice(&chunk[..written]);
            }
            if input_offset >= encoded.len() {
                if remaining == 0 {
                    break;
                }
                if written == 0 {
                    anyhow::bail!("解压 Responses zstd 请求体失败：压缩帧不完整");
                }
            }
            if consumed == 0 && written == 0 {
                anyhow::bail!("解压 Responses zstd 请求体失败：解码器未推进");
            }
        }
        Ok(())
    })?;
    drop(encoded);
    shrink_request_body_budget(&mut permit, decoded.capacity())?;
    Ok((decoded, permit))
}

pub(crate) fn request_body_budget_permit_count(wire_bytes: usize) -> Result<usize> {
    if wire_bytes > MAX_REQUEST_BYTES {
        return Err(RequestBodyTooLarge {
            bytes: wire_bytes,
            decoded: false,
        }
        .into());
    }
    let estimated_memory = wire_bytes.saturating_mul(REQUEST_MEMORY_BUDGET_MULTIPLIER);
    Ok(estimated_memory.div_ceil(REQUEST_BODY_BUDGET_UNIT_BYTES))
}

/// 名额按正文大小的固定倍数预留，反推即可判断请求正文是否至少有 `bytes` 大。
pub(crate) fn request_budget_covers(permit: Option<&OwnedSemaphorePermit>, bytes: usize) -> bool {
    permit.is_some_and(|permit| {
        permit
            .num_permits()
            .saturating_mul(REQUEST_BODY_BUDGET_UNIT_BYTES)
            >= bytes.saturating_mul(REQUEST_MEMORY_BUDGET_MULTIPLIER)
    })
}

pub(crate) fn grow_request_body_budget(
    permit: &mut Option<OwnedSemaphorePermit>,
    body_budget: &Arc<Semaphore>,
    bytes: usize,
) -> Result<()> {
    let Some(additional_permit) =
        reserve_request_body_budget_growth(permit.as_ref(), body_budget, bytes)?
    else {
        return Ok(());
    };
    if let Some(held) = permit.as_mut() {
        held.merge(additional_permit);
    } else {
        *permit = Some(additional_permit);
    }
    Ok(())
}

pub(crate) fn reserve_request_body_budget_growth(
    permit: Option<&OwnedSemaphorePermit>,
    body_budget: &Arc<Semaphore>,
    bytes: usize,
) -> Result<Option<OwnedSemaphorePermit>> {
    let required = request_body_budget_permit_count(bytes)?;
    let held = permit.map(OwnedSemaphorePermit::num_permits).unwrap_or(0);
    let additional = required.saturating_sub(held);
    if additional == 0 {
        return Ok(None);
    }
    let additional = u32::try_from(additional).context("请求体解压预算超出内部上限")?;
    Arc::clone(body_budget)
        .try_acquire_many_owned(additional)
        .map(Some)
        .map_err(|_| anyhow::Error::new(RequestBodyBudgetUnavailable))
}

fn shrink_request_body_budget(
    permit: &mut Option<OwnedSemaphorePermit>,
    decoded_bytes: usize,
) -> Result<()> {
    let desired = request_body_budget_permit_count(decoded_bytes)?;
    let Some(mut held) = permit.take() else {
        return Ok(());
    };
    if desired == 0 {
        return Ok(());
    }
    if desired > held.num_permits() {
        anyhow::bail!("Responses 请求体解压预算不足");
    }
    if desired == held.num_permits() {
        *permit = Some(held);
        return Ok(());
    }
    let retained = held
        .split(desired)
        .context("缩减 Responses 请求体解压预算失败")?;
    drop(held);
    *permit = Some(retained);
    Ok(())
}

fn is_http_token(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | 39
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

fn is_http_header_value(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte == b'\t' || (0x20..=0x7e).contains(&byte) || byte >= 0x80)
}

pub(crate) fn find_header_end(buffer: &[u8]) -> Option<usize> {
    memchr::memmem::find(buffer, b"\r\n\r\n")
}

pub(crate) fn acquire_request_body_budget(
    body_budget: &Arc<Semaphore>,
    wire_bytes: usize,
) -> Result<Option<OwnedSemaphorePermit>> {
    let permits = request_body_budget_permits(wire_bytes)?;
    let Some(permits) = permits else {
        return Ok(None);
    };
    Arc::clone(body_budget)
        .try_acquire_many_owned(permits)
        .map(Some)
        .map_err(|_| anyhow::Error::new(RequestBodyBudgetUnavailable))
}

const REQUEST_BODY_BUDGET_POLL: Duration = Duration::from_millis(50);

/// 轮询空闲名额，不进入信号量的公平队列。
/// 一个需要更多名额的请求在等待时，后来的小请求只要当时放得下就可以先通过。
pub(crate) async fn acquire_request_body_budget_within(
    body_budget: &Arc<Semaphore>,
    wire_bytes: usize,
    wait: Duration,
) -> Result<Option<OwnedSemaphorePermit>> {
    let Some(permits) = request_body_budget_permits(wire_bytes)? else {
        return Ok(None);
    };
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        match Arc::clone(body_budget).try_acquire_many_owned(permits) {
            Ok(permit) => return Ok(Some(permit)),
            Err(tokio::sync::TryAcquireError::Closed) => {
                return Err(anyhow::Error::new(RequestBodyBudgetUnavailable));
            }
            Err(tokio::sync::TryAcquireError::NoPermits) => {
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    return Err(anyhow::Error::new(RequestBodyBudgetUnavailable));
                }
                tokio::time::sleep_until(std::cmp::min(deadline, now + REQUEST_BODY_BUDGET_POLL))
                    .await;
            }
        }
    }
}

fn request_body_budget_permits(wire_bytes: usize) -> Result<Option<u32>> {
    let permits = request_body_budget_permit_count(wire_bytes)?;
    if permits == 0 {
        return Ok(None);
    }
    u32::try_from(permits)
        .context("请求体缓冲预算超出内部上限")
        .map(Some)
}

/// 解析和转换结束后，预算只保留仍在内存中的那一份正文，不再按 4 倍工作集占用。
pub(crate) fn retain_compact_request_budget(
    permit: &mut Option<OwnedSemaphorePermit>,
    retained_bytes: usize,
) {
    let Some(mut held) = permit.take() else {
        return;
    };
    let desired = retained_bytes.div_ceil(REQUEST_BODY_BUDGET_UNIT_BYTES);
    if desired == 0 {
        return;
    }
    let desired = desired.min(held.num_permits());
    if desired == held.num_permits() {
        *permit = Some(held);
        return;
    }
    let Some(retained) = held.split(desired) else {
        *permit = Some(held);
        return;
    };
    drop(held);
    *permit = Some(retained);
}
