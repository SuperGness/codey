use super::*;
#[cfg(test)]
use std::{
    future::Future,
    pin::Pin,
    task::{Context as TaskContext, Poll},
};
#[cfg(test)]
use tokio::io::AsyncWrite;

pub(crate) trait ResponsesDownstream: Send {
    async fn wait_for_admission<T, F>(&mut self, future: F) -> Result<T>
    where
        T: Send,
        F: std::future::Future<Output = T> + Send,
    {
        self.wait_for_upstream(future).await
    }

    async fn write_admission_error(
        &mut self,
        status: u16,
        code: &str,
        message: String,
        route: Option<&RouteTarget>,
    ) -> Result<()> {
        self.write_error(status, code, message, route).await
    }

    async fn wait_for_upstream<T, F>(&mut self, future: F) -> Result<T>
    where
        T: Send,
        F: std::future::Future<Output = T> + Send,
    {
        Ok(future.await)
    }
    fn is_websocket(&self) -> bool {
        false
    }
    fn event_stream_started(&self) -> bool {
        false
    }

    fn set_streaming_errors(&mut self, _enabled: bool) {}

    fn set_stream_retry_status_codes(&mut self, _statuses: Arc<[u16]>) {}

    fn stream_retry_status_codes(&self) -> &[u16] {
        &[]
    }

    fn set_compaction_disconnect_monitor(&mut self, _enabled: bool) {}

    fn compaction_disconnect_monitor(&self) -> bool {
        false
    }

    fn request_log_probe(&self) -> Option<&RouteRequestLogProbe> {
        None
    }

    fn select_route(&mut self, _route: &RouteTarget) {}

    fn prepare_native_http_fallback(
        &mut self,
        _route: &RouteTarget,
        _headers: &HeaderMap,
        _body: &mut Value,
    ) -> Result<bool> {
        Ok(false)
    }

    fn adapted_history(&mut self) -> Option<&mut AdaptedResponsesHistory> {
        None
    }

    fn prepare_adapted_response_context(&mut self, body: &mut Value) -> Result<bool> {
        self.adapted_history()
            .map_or(Ok(false), |history| history.prepare(body))
    }

    async fn write_error(
        &mut self,
        status: u16,
        code: &str,
        message: String,
        route: Option<&RouteTarget>,
    ) -> Result<()>;

    async fn write_text_error(&mut self, status: u16, code: &str, message: String) -> Result<()> {
        self.write_error(status, code, message, None).await
    }

    async fn write_response_failure(&mut self, failure: &ResponsesFailure) -> Result<()> {
        self.write_error(
            failure.status,
            &failure.code,
            failure.message().into(),
            None,
        )
        .await
    }

    /// 非流式 HTTP 保留结构化错误正文；流式传输沿用失败事件契约。
    async fn write_json_response_failure(&mut self, failure: &ResponsesFailure) -> Result<()> {
        self.write_response_failure(failure).await
    }

    async fn write_json(&mut self, status: u16, value: &Value) -> Result<()>;
    async fn start_event_stream(&mut self) -> Result<()>;
    async fn write_event(&mut self, event: &Value) -> Result<()>;
    async fn write_borrowed_delta(
        &mut self,
        event_type: &'static str,
        response_id: &str,
        item_id: &str,
        output_index: usize,
        content_index: Option<usize>,
        delta: &str,
    ) -> Result<()> {
        let event = match content_index {
            Some(content_index) => json!({
                "type": event_type,
                "response_id": response_id,
                "item_id": item_id,
                "output_index": output_index,
                "content_index": content_index,
                "delta": delta,
            }),
            None => json!({
                "type": event_type,
                "response_id": response_id,
                "item_id": item_id,
                "output_index": output_index,
                "delta": delta,
            }),
        };
        self.write_event(&event).await
    }
    async fn finish_event_stream(&mut self) -> Result<()>;
    /// 仅用于已成功交付并提交的压缩响应，传输收尾不再决定逻辑结果。
    async fn finish_delivered_compaction_stream(&mut self) {
        let _ = self.finish_event_stream().await;
    }
    /// Relays a native upstream response. The probe, when present, records
    /// first-byte and completion timing; wrappers inject their own probe.
    async fn proxy_response_with_probe(
        &mut self,
        response: reqwest::Response,
        probe: Option<&RouteRequestLogProbe>,
    ) -> Result<()>;

    async fn proxy_response(&mut self, response: reqwest::Response) -> Result<()> {
        self.proxy_response_with_probe(response, None).await
    }

    async fn try_proxy_upstream_websocket_with_probe(
        &mut self,
        _route: &RouteTarget,
        _headers: &HeaderMap,
        _body: &mut Value,
        _discard_opaque_reasoning: bool,
        _probe: Option<&RouteRequestLogProbe>,
    ) -> Result<UpstreamWebSocketAttempt> {
        Ok(UpstreamWebSocketAttempt::UseHttp("websocket_not_supported"))
    }

    async fn try_proxy_upstream_websocket(
        &mut self,
        route: &RouteTarget,
        headers: &HeaderMap,
        body: &mut Value,
        discard_opaque_reasoning: bool,
    ) -> Result<UpstreamWebSocketAttempt> {
        self.try_proxy_upstream_websocket_with_probe(
            route,
            headers,
            body,
            discard_opaque_reasoning,
            None,
        )
        .await
    }
}

// 普通 HTTP 避免为每个响应块增加 async-trait 分配；压缩单独监视连接重置。
pub(crate) async fn await_upstream<D, T, F>(downstream: &mut D, future: F) -> Result<T>
where
    D: ResponsesDownstream + ?Sized,
    T: Send,
    F: std::future::Future<Output = T> + Send,
{
    if downstream.is_websocket()
        || downstream.event_stream_started()
        || downstream.compaction_disconnect_monitor()
    {
        Box::pin(downstream.wait_for_upstream(Box::pin(future))).await
    } else {
        Ok(future.await)
    }
}

#[derive(Debug)]
pub(crate) struct DownstreamClosed;

impl std::fmt::Display for DownstreamClosed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("下游连接已关闭")
    }
}

impl std::error::Error for DownstreamClosed {}

#[derive(Debug)]
pub(crate) struct DownstreamResponseInterrupt;

impl std::fmt::Display for DownstreamResponseInterrupt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("下游请求中断当前 Responses 响应")
    }
}

impl std::error::Error for DownstreamResponseInterrupt {}

pub(crate) struct ObservedResponsesDownstream<'a, D>
where
    D: ResponsesDownstream + ?Sized,
{
    inner: &'a mut D,
    probe: Option<RouteRequestLogProbe>,
}

impl<'a, D> ObservedResponsesDownstream<'a, D>
where
    D: ResponsesDownstream + ?Sized,
{
    pub(crate) fn new(inner: &'a mut D, probe: Option<RouteRequestLogProbe>) -> Self {
        Self { inner, probe }
    }

    pub(crate) fn finish_result(&self, result: &Result<()>, operation: &str) {
        let Some(probe) = self.probe.as_ref() else {
            return;
        };
        if result.is_ok() {
            probe.finish_success();
        } else if result
            .as_ref()
            .err()
            .is_some_and(|error| error.is::<DownstreamClosed>())
        {
            probe.mark_cancelled(operation);
            probe.finish_cancelled();
        } else {
            probe.mark_error(502, "upstream_response_failed");
            probe.finish_failed();
        }
    }
}

impl<D> ResponsesDownstream for ObservedResponsesDownstream<'_, D>
where
    D: ResponsesDownstream + ?Sized,
{
    async fn wait_for_admission<T, F>(&mut self, future: F) -> Result<T>
    where
        T: Send,
        F: std::future::Future<Output = T> + Send,
    {
        self.inner.wait_for_admission(future).await
    }
    async fn write_admission_error(
        &mut self,
        status: u16,
        code: &str,
        message: String,
        route: Option<&RouteTarget>,
    ) -> Result<()> {
        if let Some(probe) = &self.probe {
            if status == 499 {
                probe.mark_cancelled(code);
                probe.finish_cancelled();
            } else {
                probe.mark_error(status, code);
                probe.finish_failed();
            }
        }
        self.inner
            .write_admission_error(status, code, message, route)
            .await
    }
    async fn wait_for_upstream<T, F>(&mut self, future: F) -> Result<T>
    where
        T: Send,
        F: std::future::Future<Output = T> + Send,
    {
        let result = self.inner.wait_for_upstream(future).await;
        if let Err(error) = &result
            && error.is::<DownstreamClosed>()
            && let Some(probe) = &self.probe
        {
            probe.mark_cancelled("downstream_websocket_closed");
            probe.finish_cancelled();
        }
        result
    }
    fn is_websocket(&self) -> bool {
        self.inner.is_websocket()
    }
    fn event_stream_started(&self) -> bool {
        self.inner.event_stream_started()
    }

    fn set_streaming_errors(&mut self, enabled: bool) {
        self.inner.set_streaming_errors(enabled);
    }

    fn set_stream_retry_status_codes(&mut self, statuses: Arc<[u16]>) {
        self.inner.set_stream_retry_status_codes(statuses);
    }

    fn stream_retry_status_codes(&self) -> &[u16] {
        self.inner.stream_retry_status_codes()
    }

    fn set_compaction_disconnect_monitor(&mut self, enabled: bool) {
        self.inner.set_compaction_disconnect_monitor(enabled);
    }

    fn compaction_disconnect_monitor(&self) -> bool {
        self.inner.compaction_disconnect_monitor()
    }

    fn request_log_probe(&self) -> Option<&RouteRequestLogProbe> {
        self.probe.as_ref()
    }

    fn select_route(&mut self, route: &RouteTarget) {
        self.inner.select_route(route);
    }

    fn prepare_native_http_fallback(
        &mut self,
        route: &RouteTarget,
        headers: &HeaderMap,
        body: &mut Value,
    ) -> Result<bool> {
        self.inner
            .prepare_native_http_fallback(route, headers, body)
    }

    fn adapted_history(&mut self) -> Option<&mut AdaptedResponsesHistory> {
        self.inner.adapted_history()
    }

    async fn write_error(
        &mut self,
        status: u16,
        code: &str,
        message: String,
        route: Option<&RouteTarget>,
    ) -> Result<()> {
        if let Some(probe) = self.probe.as_ref() {
            probe.mark_error(status, code);
        }
        let result = self.inner.write_error(status, code, message, route).await;
        self.finish_result(&result, "downstream_error_write_failed");
        result
    }

    async fn write_text_error(&mut self, status: u16, code: &str, message: String) -> Result<()> {
        if let Some(probe) = self.probe.as_ref() {
            probe.mark_error(status, code);
        }
        let result = self.inner.write_text_error(status, code, message).await;
        self.finish_result(&result, "downstream_error_write_failed");
        result
    }

    async fn write_response_failure(&mut self, failure: &ResponsesFailure) -> Result<()> {
        if let Some(probe) = self.probe.as_ref() {
            probe.mark_error(failure.status, &failure.code);
        }
        let result = self.inner.write_response_failure(failure).await;
        self.finish_result(&result, "downstream_error_write_failed");
        result
    }

    async fn write_json_response_failure(&mut self, failure: &ResponsesFailure) -> Result<()> {
        if let Some(probe) = self.probe.as_ref() {
            probe.mark_error(failure.status, &failure.code);
        }
        let result = self.inner.write_json_response_failure(failure).await;
        self.finish_result(&result, "downstream_error_write_failed");
        result
    }

    async fn write_json(&mut self, status: u16, value: &Value) -> Result<()> {
        if let Some(probe) = self.probe.as_ref() {
            probe.observe_response(status, value);
        }
        let result = self.inner.write_json(status, value).await;
        if result.is_ok()
            && (200..300).contains(&status)
            && let Some(probe) = self.probe.as_ref()
        {
            probe.mark_first_downstream_content();
        }
        self.finish_result(&result, "downstream_json_write_failed");
        result
    }

    async fn start_event_stream(&mut self) -> Result<()> {
        let result = self.inner.start_event_stream().await;
        if let Some(probe) = self.probe.as_ref() {
            if result.is_ok() {
                probe.mark_response_started(200);
            } else {
                probe.mark_cancelled("downstream_stream_header_write_failed");
                probe.finish_cancelled();
            }
        }
        result
    }

    async fn write_event(&mut self, event: &Value) -> Result<()> {
        if let Some(probe) = self.probe.as_ref() {
            probe.observe_event(event);
        }
        let result = self.inner.write_event(event).await;
        if let Some(probe) = self.probe.as_ref() {
            if result.is_ok() {
                probe.mark_response_started(200);
                if responses_event_has_user_content(event) {
                    probe.mark_first_downstream_content();
                }
            } else {
                probe.mark_cancelled("downstream_event_write_failed");
                probe.finish_cancelled();
            }
        }
        result
    }

    async fn write_borrowed_delta(
        &mut self,
        event_type: &'static str,
        response_id: &str,
        item_id: &str,
        output_index: usize,
        content_index: Option<usize>,
        delta: &str,
    ) -> Result<()> {
        if let Some(probe) = self.probe.as_ref() {
            probe.observe_delta_event(event_type, Some(delta));
        }
        let result = self
            .inner
            .write_borrowed_delta(
                event_type,
                response_id,
                item_id,
                output_index,
                content_index,
                delta,
            )
            .await;
        if let Some(probe) = self.probe.as_ref() {
            if result.is_ok() {
                probe.mark_response_started(200);
                if !delta.is_empty() && responses_event_type_has_user_content(event_type) {
                    probe.mark_first_downstream_content();
                }
            } else {
                probe.mark_cancelled("downstream_event_write_failed");
                probe.finish_cancelled();
            }
        }
        result
    }

    async fn finish_event_stream(&mut self) -> Result<()> {
        let result = self.inner.finish_event_stream().await;
        self.finish_result(&result, "downstream_stream_finish_failed");
        result
    }

    async fn finish_delivered_compaction_stream(&mut self) {
        if let Some(probe) = self.probe.as_ref() {
            probe.finish_success();
        }
        self.inner.finish_delivered_compaction_stream().await;
    }

    async fn proxy_response_with_probe(
        &mut self,
        response: reqwest::Response,
        probe: Option<&RouteRequestLogProbe>,
    ) -> Result<()> {
        let result = self
            .inner
            .proxy_response_with_probe(response, probe.or(self.probe.as_ref()))
            .await;
        self.finish_result(&result, "downstream_proxy_write_failed");
        result
    }

    async fn try_proxy_upstream_websocket_with_probe(
        &mut self,
        route: &RouteTarget,
        headers: &HeaderMap,
        body: &mut Value,
        discard_opaque_reasoning: bool,
        probe: Option<&RouteRequestLogProbe>,
    ) -> Result<UpstreamWebSocketAttempt> {
        let result = self
            .inner
            .try_proxy_upstream_websocket_with_probe(
                route,
                headers,
                body,
                discard_opaque_reasoning,
                probe.or(self.probe.as_ref()),
            )
            .await;
        match &result {
            Ok(UpstreamWebSocketAttempt::Completed) => {
                if let Some(probe) = self.probe.as_ref() {
                    probe.finish_success();
                }
            }
            Ok(UpstreamWebSocketAttempt::UseHttp(_)) => {}
            Err(error) => {
                if let Some(probe) = self.probe.as_ref() {
                    if error.is::<DownstreamClosed>() {
                        probe.mark_cancelled("downstream_websocket_closed");
                    } else {
                        probe.mark_error(502, "upstream_websocket_proxy_failed");
                    }
                }
            }
        }
        result
    }
}

pub(crate) struct HttpResponsesDownstream {
    pub(crate) stream: TcpStream,
    event_stream_started: bool,
    streaming_errors: bool,
    compaction_disconnect_monitor: bool,
    stream_retry_status_codes: Arc<[u16]>,
    #[cfg(test)]
    write_pause: Option<(usize, oneshot::Receiver<()>)>,
}

impl HttpResponsesDownstream {
    pub(crate) fn new(stream: TcpStream) -> Self {
        Self {
            stream,
            event_stream_started: false,
            streaming_errors: false,
            compaction_disconnect_monitor: false,
            stream_retry_status_codes: Arc::from([]),
            #[cfg(test)]
            write_pause: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn pause_json_write_after(&mut self, bytes: usize) -> oneshot::Sender<()> {
        let (resume, resumed) = oneshot::channel();
        self.write_pause = Some((bytes, resumed));
        resume
    }

    async fn write_normalized_event(&mut self, event: &Value) -> Result<()> {
        begin_compaction_delivery();
        write_responses_sse_event(&mut self.stream, event).await
    }
}

#[cfg(test)]
struct ControlledHttpWrite<'a> {
    stream: &'a mut TcpStream,
    remaining: Option<usize>,
    resume: Option<oneshot::Receiver<()>>,
}

#[cfg(test)]
impl AsyncWrite for ControlledHttpWrite<'_> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        // 写出真实响应的指定前缀后暂停，恢复信号也负责唤醒写入任务。
        if this.remaining == Some(0) && !bytes.is_empty() {
            let Some(resume) = this.resume.as_mut() else {
                return Poll::Pending;
            };
            let resumed = std::task::ready!(Pin::new(resume).poll(cx));
            this.resume = None;
            if resumed.is_err() {
                return Poll::Pending;
            }
            this.remaining = None;
        }
        let bytes = match this.remaining {
            Some(remaining) => &bytes[..bytes.len().min(remaining)],
            None => bytes,
        };
        let written = std::task::ready!(Pin::new(&mut *this.stream).poll_write(cx, bytes))?;
        if let Some(remaining) = &mut this.remaining {
            *remaining -= written;
        }
        Poll::Ready(Ok(written))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.get_mut().stream).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.get_mut().stream).poll_shutdown(cx)
    }
}

impl ResponsesDownstream for HttpResponsesDownstream {
    async fn wait_for_admission<T, F>(&mut self, future: F) -> Result<T>
    where
        T: Send,
        F: std::future::Future<Output = T> + Send,
    {
        await_http_admission(&mut self.stream, future).await
    }
    async fn write_admission_error(
        &mut self,
        status: u16,
        code: &str,
        message: String,
        route: Option<&RouteTarget>,
    ) -> Result<()> {
        begin_compaction_delivery();
        write_error_response(&mut self.stream, status, code, message, route).await
    }
    fn event_stream_started(&self) -> bool {
        self.event_stream_started
    }

    fn set_streaming_errors(&mut self, enabled: bool) {
        self.streaming_errors = enabled;
    }

    fn set_stream_retry_status_codes(&mut self, statuses: Arc<[u16]>) {
        self.stream_retry_status_codes = statuses;
    }

    fn stream_retry_status_codes(&self) -> &[u16] {
        &self.stream_retry_status_codes
    }

    fn set_compaction_disconnect_monitor(&mut self, enabled: bool) {
        self.compaction_disconnect_monitor = enabled;
    }

    fn compaction_disconnect_monitor(&self) -> bool {
        self.compaction_disconnect_monitor
    }

    async fn wait_for_upstream<T, F>(&mut self, future: F) -> Result<T>
    where
        T: Send,
        F: std::future::Future<Output = T> + Send,
    {
        if self.event_stream_started {
            await_http_stream_upstream(&mut self.stream, future).await
        } else if self.compaction_disconnect_monitor {
            await_http_admission(&mut self.stream, future).await
        } else {
            Ok(future.await)
        }
    }

    async fn write_error(
        &mut self,
        status: u16,
        code: &str,
        message: String,
        route: Option<&RouteTarget>,
    ) -> Result<()> {
        begin_compaction_delivery();
        if self.streaming_errors || self.event_stream_started {
            return self
                .write_response_failure(&ResponsesFailure::new(status, code, message, route))
                .await;
        }
        write_error_response(&mut self.stream, status, code, message, route).await
    }

    async fn write_text_error(&mut self, status: u16, code: &str, message: String) -> Result<()> {
        begin_compaction_delivery();
        if self.streaming_errors || self.event_stream_started {
            return self.write_error(status, code, message, None).await;
        }
        write_text_error_response(&mut self.stream, status, code, message).await
    }

    async fn write_response_failure(&mut self, failure: &ResponsesFailure) -> Result<()> {
        begin_compaction_delivery();
        if self.streaming_errors || self.event_stream_started {
            self.start_event_stream().await?;
            let event =
                failure.normalized_event_with_status_codes(self.stream_retry_status_codes());
            self.write_normalized_event(&event).await?;
            self.finish_event_stream().await
        } else if failure.code == CONTEXT_LENGTH_EXCEEDED {
            write_json_response(
                &mut self.stream,
                failure.status,
                &json!({
                    "error": failure.event["response"]["error"],
                }),
            )
            .await
        } else {
            write_text_error_response_with_retry_after(
                &mut self.stream,
                failure.status,
                &failure.code,
                failure.message(),
                failure
                    .retry_advice
                    .as_ref()
                    .map(|advice| advice.header.as_str()),
            )
            .await
        }
    }

    async fn write_json_response_failure(&mut self, failure: &ResponsesFailure) -> Result<()> {
        begin_compaction_delivery();
        if self.streaming_errors || self.event_stream_started {
            return self.write_response_failure(failure).await;
        }
        write_json_response_with_retry_after(
            &mut self.stream,
            failure.status,
            &json!({"error": failure.event["response"]["error"]}),
            failure
                .retry_advice
                .as_ref()
                .map(|advice| advice.header.as_str()),
        )
        .await
    }

    async fn write_json(&mut self, status: u16, value: &Value) -> Result<()> {
        begin_compaction_delivery();
        #[cfg(test)]
        if let Some((remaining, resume)) = self.write_pause.take() {
            let mut stream = ControlledHttpWrite {
                stream: &mut self.stream,
                remaining: Some(remaining),
                resume: Some(resume),
            };
            return write_json_response(&mut stream, status, value).await;
        }
        write_json_response(&mut self.stream, status, value).await
    }

    async fn start_event_stream(&mut self) -> Result<()> {
        begin_compaction_delivery();
        if self.event_stream_started {
            return Ok(());
        }
        let header = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream; charset=utf-8\r\ncache-control: no-cache\r\ntransfer-encoding: chunked\r\n{}connection: close\r\n\r\n",
            router_request_id_header()
        );
        write_all_with_timeout(
            &mut self.stream,
            header.as_bytes(),
            "写入 Responses SSE 响应头失败",
        )
        .await?;
        self.event_stream_started = true;
        Ok(())
    }

    async fn write_event(&mut self, event: &Value) -> Result<()> {
        begin_compaction_delivery();
        let event =
            normalized_response_event_with_status_codes(event, self.stream_retry_status_codes());
        self.write_normalized_event(&event).await
    }

    async fn write_borrowed_delta(
        &mut self,
        event_type: &'static str,
        response_id: &str,
        item_id: &str,
        output_index: usize,
        content_index: Option<usize>,
        delta: &str,
    ) -> Result<()> {
        begin_compaction_delivery();
        write_responses_sse_delta_event(
            &mut self.stream,
            event_type,
            response_id,
            item_id,
            output_index,
            content_index,
            delta,
        )
        .await
    }

    async fn finish_event_stream(&mut self) -> Result<()> {
        finish_chunked_response(&mut self.stream).await
    }

    async fn proxy_response_with_probe(
        &mut self,
        response: reqwest::Response,
        probe: Option<&RouteRequestLogProbe>,
    ) -> Result<()> {
        let retry_status_codes = Arc::clone(&self.stream_retry_status_codes);
        write_proxy_response_with_retry_status_codes(
            &mut self.stream,
            response,
            probe,
            true,
            &retry_status_codes,
        )
        .await
    }
}

pub(crate) struct WebSocketResponsesDownstream {
    pub(crate) socket: BudgetedWebSocket,
    pub(crate) upstream: Option<CachedUpstreamWebSocket>,
    pub(crate) websocket_backoffs: Arc<Mutex<UpstreamWebSocketBackoffs>>,
    pub(crate) stream_id: Option<String>,
    pub(crate) adapted_history: AdaptedResponsesHistory,
    pub(crate) native_history: NativeResponsesHistory,
    pub(crate) steering: SteeringState,
    pub(crate) pending_interrupt: Option<BudgetedWebSocketMessage>,
    pub(crate) interrupt_forwarding: bool,
    pub(crate) terminal_started: bool,
    pub(crate) pending_messages: VecDeque<BudgetedWebSocketMessage>,
    pub(crate) request_body_budget: Arc<Semaphore>,
    pub(crate) config_changes: tokio::sync::watch::Receiver<u64>,
    pub(crate) idle_registry: Arc<Mutex<IdleDownstreamRegistry>>,
    pub(crate) stream_retry_status_codes: Arc<[u16]>,
}

fn tool_payload_field(item: &Value) -> Option<&'static str> {
    match item.get("type")?.as_str()? {
        "function_call" => Some("arguments"),
        "custom_tool_call" => Some("input"),
        _ => None,
    }
}

fn streamed_item_complete(item: &Value) -> bool {
    item.get("type").is_some_and(Value::is_string)
        && tool_payload_field(item).is_none_or(|field| {
            item.get(field)
                .and_then(Value::as_str)
                .is_some_and(|value| !value.is_empty())
        })
}

/// Items are the same history entry when they describe the same tool call, or
/// failing that share an item id. Tool calls compare by call id first because
/// an upstream may renumber an item id while keeping the call.
fn same_history_item(left: &Value, right: &Value) -> bool {
    fn non_empty_str<'a>(item: &'a Value, key: &str) -> Option<&'a str> {
        item.get(key)
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
    }
    fn identity(item: &Value) -> Option<(bool, &str)> {
        non_empty_str(item, "call_id")
            .map(|id| (true, id))
            .or_else(|| non_empty_str(item, "id").map(|id| (false, id)))
    }
    match (identity(left), identity(right)) {
        // Preserve the original prefixed-string comparison even when an item
        // id itself starts with `call_id:`.
        (Some((true, left_call)), Some((false, right_id))) => {
            right_id.strip_prefix("call_id:") == Some(left_call)
                || non_empty_str(left, "id") == Some(right_id)
        }
        (Some((false, left_id)), Some((true, right_call))) => {
            left_id.strip_prefix("call_id:") == Some(right_call)
                || non_empty_str(right, "id") == Some(left_id)
        }
        (Some((_, left)), Some((_, right))) => left == right,
        _ => false,
    }
}

/// 同一调用可能在条目完成或响应完成时再次出现，空占位符不能覆盖已收到的参数。
fn merge_streamed_tool_payload(later: &mut Value, earlier: &mut Value) {
    let Some(field) = tool_payload_field(later) else {
        return;
    };
    if tool_payload_field(earlier) != Some(field) {
        return;
    }
    let placeholder = later.get(field).is_none_or(|value| {
        value.is_null()
            || value.as_str().is_some_and(|text| {
                let trimmed = text.trim();
                trimmed.is_empty()
                    || trimmed
                        .strip_prefix('{')
                        .and_then(|rest| rest.strip_suffix('}'))
                        .is_some_and(|inner| inner.trim().is_empty())
            })
    });
    if placeholder
        && earlier[field]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
    {
        later[field] = earlier[field].take();
    }
}

#[derive(Debug, Default)]
pub(crate) struct AdaptedResponsesHistory {
    pub(crate) last: Option<(String, Vec<Arc<Value>>)>,
    pub(crate) last_id_hash: Option<[u8; 32]>,
    pub(crate) pending_input: Option<Vec<Arc<Value>>>,
    pending_input_bytes: usize,
    pub(crate) requires_native_http: bool,
    last_requires_native_http: bool,
    /// Items the upstream streamed for the current turn. Streaming upstreams
    /// announce tool calls through output-item events and may omit them from
    /// the terminal `response.output`, so the terminal array alone cannot be
    /// trusted to describe the turn. Each entry carries whether the payload
    /// has arrived.
    pending_output: Vec<(usize, Value, bool)>,
    pending_output_overflowed: bool,
    last_bytes: usize,
    budget: RetainedMemoryBudget,
}

fn combine_json_array_bytes(
    existing_len: usize,
    existing_bytes: usize,
    added_len: usize,
    added_bytes: usize,
) -> usize {
    if existing_len == 0 {
        added_bytes
    } else if added_len == 0 {
        existing_bytes
    } else {
        existing_bytes.saturating_add(added_bytes).saturating_sub(1)
    }
}

const STREAMED_OUTPUT_ITEM_LIMIT: usize = 512;

fn run_history_preparation<T>(offload: bool, prepare: impl FnOnce() -> T) -> T {
    if offload {
        tokio::task::block_in_place(prepare)
    } else {
        prepare()
    }
}

fn should_offload_history_preparation(body: &Value) -> bool {
    json_value_reaches_serialized_threshold(body, REQUEST_JSON_OFFLOAD_BYTES)
        && is_multi_thread_runtime()
}

impl AdaptedResponsesHistory {
    pub(crate) fn clear_pending(&mut self) {
        self.pending_input = None;
        self.pending_input_bytes = 0;
        self.pending_output.clear();
        self.pending_output_overflowed = false;
        self.budget
            .resize(self.last_bytes)
            .expect("releasing retained history budget cannot fail");
    }

    pub(crate) fn clear_all(&mut self) {
        self.last = None;
        self.last_id_hash = None;
        self.last_requires_native_http = false;
        self.last_bytes = 0;
        self.clear_pending();
    }

    pub(crate) fn reset_pending_input_for_compaction(&mut self) {
        self.pending_input = Some(Vec::new());
        self.pending_input_bytes = 2;
    }

    pub(crate) fn last_response_id_hash(&self) -> Option<[u8; 32]> {
        self.last_id_hash.or_else(|| {
            self.last
                .as_ref()
                .map(|(response_id, _)| Sha256::digest(response_id.as_bytes()).into())
        })
    }

    /// Retain the output items of the turn being built. A streaming upstream
    /// can report a tool call only through its output-item events while the
    /// terminal event omits it, which would strand that call's result next
    /// turn as an unpaired tool result.
    pub(crate) fn record_output_item(&mut self, event: &Value) {
        if self.pending_input.is_none() {
            return;
        }
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let index = event
            .get("output_index")
            .and_then(Value::as_u64)
            .map(|index| index as usize);
        match kind {
            "response.output_item.added" | "response.output_item.done" => {
                let Some(item) = event.get("item").filter(|item| item.is_object()) else {
                    return;
                };
                // A skeleton announced by `added` still needs its arguments.
                let complete = kind == "response.output_item.done" || streamed_item_complete(item);
                self.store_streamed_item(
                    index.unwrap_or(self.pending_output.len()),
                    item.clone(),
                    complete,
                );
            }
            "response.function_call_arguments.done" | "response.custom_tool_call_input.done" => {
                let field = if kind == "response.function_call_arguments.done" {
                    "arguments"
                } else {
                    "input"
                };
                let Some(value) = event.get(field).filter(|value| !value.is_null()) else {
                    return;
                };
                let Some(index) = index.or_else(|| self.streamed_item_index(event)) else {
                    return;
                };
                let Some(existing) = self
                    .pending_output
                    .iter_mut()
                    .find(|(slot, _, _)| *slot == index)
                else {
                    return;
                };
                if let Some(item) = existing.1.as_object_mut() {
                    item.insert(field.to_string(), value.clone());
                }
                existing.2 = true;
            }
            _ => {}
        }
    }

    fn store_streamed_item(&mut self, index: usize, mut item: Value, complete: bool) {
        if let Some(existing) = self
            .pending_output
            .iter_mut()
            .find(|(slot, _, _)| *slot == index)
        {
            if complete || !existing.2 {
                if existing.2 && same_history_item(&item, &existing.1) {
                    merge_streamed_tool_payload(&mut item, &mut existing.1);
                }
                existing.1 = item;
                existing.2 = complete;
            }
            return;
        }
        if self.pending_output.len() >= STREAMED_OUTPUT_ITEM_LIMIT {
            self.pending_output_overflowed = true;
            return;
        }
        self.pending_output.push((index, item, complete));
    }

    /// Match an arguments/input event to an already announced item by its id.
    fn streamed_item_index(&self, event: &Value) -> Option<usize> {
        let item_id = event
            .get("item_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())?;
        self.pending_output
            .iter()
            .find(|(_, item, _)| item.get("id").and_then(Value::as_str) == Some(item_id))
            .map(|(index, _, _)| *index)
    }

    pub(crate) fn has_streamed_output(&self) -> bool {
        !self.pending_output.is_empty()
    }

    /// 流式输出补齐终态缺失的条目和空推理，跳过缺少参数的工具调用。
    fn take_streamed_output(&mut self, terminal: &[Value]) -> Vec<Value> {
        let mut streamed = std::mem::take(&mut self.pending_output);
        if streamed.is_empty() {
            return terminal.to_vec();
        }
        streamed.sort_by_key(|(index, _, _)| *index);
        let mut merged = terminal.to_vec();
        for (index, mut item, complete) in streamed {
            if !complete {
                continue;
            }
            // 匿名输出也可能同时出现在流式事件和终态中；仅按位置去重，
            // 保留不同位置上内容相同的合法消息。
            if merged.get(index) == Some(&item) {
                continue;
            }
            if let Some(existing) = merged
                .iter_mut()
                .find(|existing| same_history_item(existing, &item))
            {
                merge_streamed_tool_payload(existing, &mut item);
                // 终态有时只带推理 ID，保留同一条流式输出中可恢复的内容。
                if existing["type"] == "reasoning"
                    && item["type"] == "reasoning"
                    && !replayable_reasoning_item(existing)
                    && replayable_reasoning_item(&item)
                {
                    *existing = item;
                }
                continue;
            }
            if index < merged.len() {
                merged.insert(index, item);
            } else {
                merged.push(item);
            }
        }
        merged
    }

    pub(crate) fn prepare(&mut self, body: &mut Value) -> Result<bool> {
        self.prepare_context_maybe_offloaded(body, false, true, None)
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        self.last_bytes
    }

    pub(crate) fn stage_native(
        &mut self,
        body: &mut Value,
        previous: Option<&Self>,
    ) -> Result<bool> {
        self.prepare_context_maybe_offloaded(body, true, false, previous)
    }

    fn prepare_context_maybe_offloaded(
        &mut self,
        body: &mut Value,
        native: bool,
        expand: bool,
        previous_history: Option<&Self>,
    ) -> Result<bool> {
        let offload = should_offload_history_preparation(body);
        run_history_preparation(offload, || {
            self.prepare_context(body, native, expand, previous_history)
        })
    }

    fn prepare_context(
        &mut self,
        body: &mut Value,
        native: bool,
        expand: bool,
        previous_history: Option<&Self>,
    ) -> Result<bool> {
        self.pending_input = None;
        self.pending_input_bytes = 0;
        self.pending_output.clear();
        self.pending_output_overflowed = false;
        self.budget.resize(self.last_bytes)?;
        // Count without allocating a second encoded request. Reserve before
        // retaining history in pending state and (for adapted routes) expanding the body.
        let request_bytes = bounded_json_bytes(body, MAX_REQUEST_BYTES)?;
        let Some(object) = body.as_object_mut() else {
            return Ok(false);
        };
        let previous_response_id = object
            .get("previous_response_id")
            .filter(|value| !value.is_null())
            .and_then(Value::as_str)
            .map(str::trim);
        let (last, previous_bytes, previous_requires_http) = previous_history.map_or(
            (&self.last, self.last_bytes, self.last_requires_native_http),
            |history| {
                (
                    &history.last,
                    history.last_bytes,
                    history.requires_native_http,
                )
            },
        );
        let previous = if let Some(previous_response_id) = previous_response_id {
            if !native && !is_codey_synthetic_response_id(previous_response_id) {
                return Ok(false);
            }
            let Some((_, context)) = last
                .as_ref()
                .filter(|(response_id, _)| response_id == previous_response_id)
            else {
                return Err(MissingResponseHistory.into());
            };
            Some(context)
        } else {
            None
        };
        let expanded_bytes = request_bytes.saturating_add(if previous.is_some() {
            previous_bytes
        } else {
            0
        });
        if expanded_bytes > MAX_REQUEST_BYTES {
            anyhow::bail!("展开后的会话历史超过上限，请先压缩上下文");
        }
        // RetainedMemoryBudget::resize 内部已乘以 REQUEST_MEMORY_BUDGET_MULTIPLIER (4x)，
        // 这里不能再对 expanded_bytes 额外乘 2（否则 8x 会误杀合法的 40~64 MiB 续接请求）。
        self.budget
            .resize(self.last_bytes.saturating_add(expanded_bytes))?;
        let input = match object.get("input") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(input)) => input.clone(),
            Some(Value::String(input)) if native => vec![json!({"role":"user","content":input})],
            Some(input @ (Value::String(_) | Value::Object(_))) => vec![input.clone()],
            Some(_) => return Ok(false),
        };
        let input_bytes = bounded_json_bytes(&input, MAX_REQUEST_BYTES)?;
        self.requires_native_http = (previous.is_some() && previous_requires_http)
            || input.iter().any(native_item_requires_http);
        let prev_len = previous.map_or(0, Vec::len);
        let mut context = Vec::with_capacity(prev_len + input.len());
        if let Some(prev) = previous {
            context.extend(prev.iter().cloned());
        }
        context.extend(input.into_iter().map(Arc::new));
        let pending_bytes = if previous.is_some() {
            combine_json_array_bytes(
                prev_len,
                previous_bytes,
                context.len() - prev_len,
                input_bytes,
            )
        } else {
            input_bytes
        };
        if !expand || previous_response_id.is_none() {
            self.pending_input = Some(context);
            self.pending_input_bytes = pending_bytes;
            return Ok(false);
        }
        let expanded: Vec<Value> = context.iter().map(|item| (**item).clone()).collect();
        self.pending_input = Some(context);
        self.pending_input_bytes = pending_bytes;
        object.remove("previous_response_id");
        object.insert("input".to_string(), Value::Array(expanded));
        Ok(true)
    }

    pub(crate) fn remember(&mut self, response_id: &str, output: &[Value]) -> Result<()> {
        self.stage_output(output)?;
        self.commit_response(response_id);
        Ok(())
    }

    // 先校验并预留本轮所需的空间。发送失败或取消时，clear_pending 会丢弃
    // 本轮输入和输出，上一轮已交付的历史仍可用于续接。
    pub(crate) fn stage_output(&mut self, output: &[Value]) -> Result<()> {
        if self.pending_input.is_none() {
            self.clear_pending();
            return Ok(());
        }
        if self.pending_output_overflowed {
            anyhow::bail!("流式输出条目超过会话历史上限，无法确认完整上下文，请重新发送完整输入");
        }
        let output = self.take_streamed_output(output);
        self.requires_native_http |= output.iter().any(native_item_requires_http);
        let output_bytes = bounded_json_bytes(&output, MAX_REQUEST_BYTES)?;
        let pending_len = self
            .pending_input
            .as_ref()
            .expect("pending input was checked")
            .len();
        let bytes = combine_json_array_bytes(
            pending_len,
            self.pending_input_bytes,
            output.len(),
            output_bytes,
        );
        if bytes > MAX_REQUEST_BYTES {
            anyhow::bail!("会话历史超过上限，请先压缩上下文");
        }
        self.budget
            .resize(self.last_bytes.saturating_add(bytes.saturating_mul(2)))?;
        self.pending_input
            .as_mut()
            .expect("pending input was checked")
            .extend(output.into_iter().map(Arc::new));
        self.pending_input_bytes = bytes;
        Ok(())
    }

    pub(crate) fn commit_response(&mut self, response_id: &str) {
        let Some(context) = self.pending_input.take() else {
            return;
        };
        // ponytail: Codex continuations are linear; retain branches only if a client needs them.
        self.last_id_hash = Some(Sha256::digest(response_id.as_bytes()).into());
        self.last = Some((response_id.to_string(), context));
        self.last_requires_native_http = self.requires_native_http;
        self.last_bytes = std::mem::take(&mut self.pending_input_bytes);
        self.budget
            .resize(self.last_bytes)
            .expect("releasing retained history budget cannot fail");
    }
}

#[cfg(test)]
mod history_tests {
    use super::*;

    #[test]
    fn history_item_identity_preserves_call_priority_and_prefixed_ids() {
        for (left, right, same) in [
            (
                json!({"call_id":"call","id":"old"}),
                json!({"call_id":"call","id":"new"}),
                true,
            ),
            (
                json!({"call_id":"one","id":"item"}),
                json!({"call_id":"two","id":"item"}),
                false,
            ),
            (
                json!({"call_id":"call"}),
                json!({"id":"call_id:call"}),
                true,
            ),
            (
                json!({"call_id":"call_id:call"}),
                json!({"id":"call_id:call_id:call"}),
                true,
            ),
            (json!({"call_id":"call"}), json!({"id":"call"}), false),
            (
                json!({"call_id":"","id":"item"}),
                json!({"id":"item"}),
                true,
            ),
            (json!({"call_id":1,"id":"item"}), json!({"id":"item"}), true),
            (json!({"call_id":" "}), json!({"id":"call_id: "}), true),
            (json!({"id":""}), json!({"id":""}), false),
            (json!({}), json!({}), false),
        ] {
            assert_eq!(same_history_item(&left, &right), same, "{left} / {right}");
            assert_eq!(same_history_item(&right, &left), same, "{right} / {left}");
        }
    }

    #[test]
    fn native_history_classifies_snapshot_continuations_and_fresh_input() {
        for opaque in [false, true] {
            let mut previous = AdaptedResponsesHistory::default();
            previous
                .stage_native(&mut json!({"input":"task"}), None)
                .unwrap();
            let output = if opaque {
                vec![json!({"type":"web_search_call","id":"search"})]
            } else {
                vec![json!({"role":"assistant","content":"done"})]
            };
            previous.remember("resp-first", &output).unwrap();
            for new_opaque in [false, true] {
                let input = if new_opaque {
                    json!([{"type":"web_search_call","id":"new-search"}])
                } else {
                    json!([{"role":"user","content":"next"}])
                };
                let mut next = AdaptedResponsesHistory::default();
                let mut continuation = json!({"previous_response_id":"resp-first","input":input});
                let original = continuation.clone();
                assert!(
                    !next
                        .stage_native(&mut continuation, Some(&previous))
                        .unwrap()
                );
                assert_eq!(continuation, original);
                assert_eq!(next.requires_native_http, opaque || new_opaque);
                assert_eq!(next.pending_input.as_ref().unwrap().len(), 3);

                next.stage_native(&mut json!({"input":"fresh"}), None)
                    .unwrap();
                assert!(!next.requires_native_http);
                assert_eq!(
                    next.pending_input.unwrap(),
                    vec![Arc::new(json!({"role":"user","content":"fresh"}))]
                );
            }
        }
    }

    #[test]
    fn local_history_rechecks_the_snapshot_after_an_abandoned_turn() {
        for opaque in [false, true] {
            let mut history = AdaptedResponsesHistory::default();
            let opaque_item = json!({"type":"web_search_call","id":"search"});
            history
                .stage_native(&mut json!({"input":"task"}), None)
                .unwrap();
            history
                .remember(
                    "resp-first",
                    &if opaque {
                        vec![opaque_item.clone()]
                    } else {
                        vec![]
                    },
                )
                .unwrap();
            let abandoned_input = if opaque {
                json!("safe")
            } else {
                json!([opaque_item])
            };
            history
                .stage_native(&mut json!({"input":abandoned_input}), None)
                .unwrap();
            assert_eq!(history.requires_native_http, !opaque);
            history.clear_pending();
            history
                .stage_native(
                    &mut json!({"previous_response_id":"resp-first","input":"next"}),
                    None,
                )
                .unwrap();
            assert_eq!(history.requires_native_http, opaque);

            let error = history
                .stage_native(
                    &mut json!({"previous_response_id":"missing","input":"next"}),
                    None,
                )
                .unwrap_err();
            assert!(error.to_string().contains("会话历史已失效"));
            assert!(history.pending_input.is_none());
        }
    }

    fn history_threshold_body(at_threshold: bool) -> Value {
        let overhead = serde_json::to_vec(&json!({"input": ""})).unwrap().len();
        let len = REQUEST_JSON_OFFLOAD_BYTES - overhead - 1 + usize::from(at_threshold);
        json!({"input": "x".repeat(len)})
    }

    fn history_input(at_threshold: bool) -> Value {
        let overhead = serde_json::to_vec(&json!({"input": ""})).unwrap().len();
        let len = REQUEST_JSON_OFFLOAD_BYTES - overhead - 1 + usize::from(at_threshold);
        json!("x".repeat(len))
    }

    #[test]
    fn history_offload_threshold_uses_the_existing_request_boundary() {
        let small = history_threshold_body(false);
        let large = history_threshold_body(true);
        assert_eq!(
            serde_json::to_vec(&small).unwrap().len(),
            REQUEST_JSON_OFFLOAD_BYTES - 1
        );
        assert_eq!(
            serde_json::to_vec(&large).unwrap().len(),
            REQUEST_JSON_OFFLOAD_BYTES
        );
        assert!(!json_value_reaches_serialized_threshold(
            &small,
            REQUEST_JSON_OFFLOAD_BYTES
        ));
        assert!(json_value_reaches_serialized_threshold(
            &large,
            REQUEST_JSON_OFFLOAD_BYTES
        ));

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            assert!(!should_offload_history_preparation(&small));
            assert!(should_offload_history_preparation(&large));
        });

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            assert!(!should_offload_history_preparation(&large));
        });
    }

    #[test]
    fn offloaded_history_preserves_expansion_budget_and_missing_history_behavior() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut history = AdaptedResponsesHistory::default();
            let mut first = history_threshold_body(false);
            assert!(!history.prepare(&mut first).unwrap());
            history
                .remember(
                    "resp_codey_large",
                    &[json!({"role":"assistant","content":"ok"})],
                )
                .unwrap();

            let mut continuation = json!({
                "previous_response_id": "resp_codey_large",
                "input": history_input(true),
            });
            assert!(history.prepare(&mut continuation).unwrap());
            assert!(continuation.get("previous_response_id").is_none());
            assert_eq!(
                continuation["input"],
                json!([
                    history_input(false),
                    {"role":"assistant","content":"ok"},
                    history_input(true),
                ])
            );
            assert_eq!(history.pending_input.as_ref().unwrap().len(), 3);

            history.clear_pending();
            let mut missing = json!({
                "input": history_threshold_body(true)["input"].clone(),
            });
            missing["previous_response_id"] = json!("resp_codey_missing");
            let original = missing.clone();
            let error = history.prepare(&mut missing).unwrap_err();
            assert!(error.is::<MissingResponseHistory>());
            assert_eq!(missing, original);
            assert!(history.pending_input.is_none());

            let mut history = AdaptedResponsesHistory {
                last: Some((
                    "resp-retained".into(),
                    vec![Arc::new(json!({"role":"assistant","content":"retained"}))],
                )),
                last_bytes: RETAINED_RESPONSE_BUDGET_BYTES,
                ..Default::default()
            };
            let mut body = json!({
                "input": history_threshold_body(true)["input"].clone(),
            });
            let original = body.clone();
            assert!(history.prepare(&mut body).is_err());
            assert_eq!(body, original);
            assert!(history.pending_input.is_none());
        });
    }
}
