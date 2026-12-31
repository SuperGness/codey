use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
#[cfg(test)]
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::sha2::{Digest, Sha256};
use crate::uuid::Uuid;
use anyhow::{Context, Result};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use hyper_util::client::proxy::matcher::Matcher as SystemProxyMatcher;
use reqwest::header::{
    AUTHORIZATION, CONTENT_ENCODING, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue,
};
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
#[cfg(test)]
use tokio::sync::mpsc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};
use tokio::task::JoinSet;
#[cfg(test)]
use tokio_tungstenite::connect_async_with_config;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::server::{
    ErrorResponse as WebSocketErrorResponse, Request as WebSocketRequest,
    Response as WebSocketResponse,
};
use tokio_tungstenite::tungstenite::http::{
    StatusCode as WebSocketStatusCode, Uri as WebSocketUri,
};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{
    Error as WebSocketError, Message as WebSocketMessage, Utf8Bytes as WebSocketText,
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, accept_hdr_async_with_config};

use crate::config::{
    CodeyConfig, ProviderProfile, RouteRequestLogBackend, UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES,
    UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS, UPSTREAM_PROTOCOL_OPENAI_RESPONSES,
};
use crate::model_id;
use crate::route_request_log::{
    FirstByteSource, RequestBodySummary, RequestProtocol, RouteRequestLogClearResult,
    RouteRequestLogController, RouteRequestLogGuard, RouteRequestLogProbe, RouteRequestLogQuery,
    RouteRequestLogReconfigure, RouteRequestLogStart, UpstreamTransport,
    observe_upstream_response_model, usage_fields, valid_usage,
};
use crate::system_proxy_client::SystemProxyClient;

pub(crate) const ROUTER_PROVIDER_ID: &str = "codey_router";
/// 旧版远程压缩 Provider。恢复绑定到它的历史会话时使用同一网关，不作为新会话默认值。
pub(crate) const REMOTE_COMPACTION_PROVIDER_ID: &str = "codey_router_remote";
/// 写入托管配置并用于新会话的 Provider。压缩能力由网关按线路分流。
pub(crate) const ROUTER_PROVIDER_IDS: [&str; 1] = [ROUTER_PROVIDER_ID];
/// Codey 曾使用过的 Provider ID，只用于识别历史会话、运行时兼容和冲突检查。
pub(crate) const OWNED_ROUTER_PROVIDER_IDS: [&str; 2] =
    [ROUTER_PROVIDER_ID, REMOTE_COMPACTION_PROVIDER_ID];

pub(crate) fn is_router_provider(id: &str) -> bool {
    OWNED_ROUTER_PROVIDER_IDS.contains(&id)
}
pub(crate) const ROUTER_AUTH_HEADER: &str = "x-codey-router-token";
const TURN_METADATA_HEADER: &str = "x-codex-turn-metadata";
const ROUTE_METADATA_KEY: &str = "codey_route";
const CHATGPT_ACCOUNT_ID_HEADER: &str = "chatgpt-account-id";
const PROMPT_CACHE_KEY_HEADER: &str = "prompt-cache-key";
const PROMPT_CACHE_KEY_COMPAT_HEADER: &str = "prompt_cache_key";
const PROMPT_CACHE_KEY_BODY_FIELD: &str = "prompt_cache_key";
pub(crate) const CODEX_AUTO_REVIEW_MODEL: &str = "codex-auto-review";

const MAX_REQUEST_BYTES: usize = 64 * 1024 * 1024;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_UPSTREAM_ERROR_BYTES: usize = crate::route_request_log::MAX_LOG_ERROR_BYTES;
const MAX_UPSTREAM_RESPONSE_BYTES: usize = 128 * 1024 * 1024;
const MAX_UPSTREAM_SSE_BUFFER_BYTES: usize = 2 * 1024 * 1024;
const RETAINED_RESPONSE_BUDGET_BYTES: usize = 512 * 1024 * 1024;
const MAX_CACHED_RESPONSE_IDS: usize = 1024;
const DOWNSTREAM_WEBSOCKET_IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const UPSTREAM_SSE_SNIFF_BYTES: usize = 1024;
const REQUEST_JSON_OFFLOAD_BYTES: usize = 256 * 1024;
const MAX_CUSTOM_TOOL_BRIDGE_DESCRIPTION_BYTES: usize = 8 * 1024;
const MAX_CUSTOM_TOOL_SOURCE_DESCRIPTION_BYTES: usize = 2 * 1024;
const MAX_CONCURRENT_CONNECTIONS: usize = 64;
// 排队连接与正在执行的连接分开计数，等待不会占满全部执行入口。
const MAX_ADMITTED_CONNECTIONS: usize = 320;
const MAX_CONCURRENT_REJECTIONS: usize = 4;
// 句柄耗尽、对端提前中止等 accept 错误通常是暂时的；监听器一旦退出，Codex
// 的所有请求都会被拒绝连接，所以只退避重试，关闭信号才结束监听。
const ACCEPT_RETRY_INITIAL_DELAY: Duration = Duration::from_millis(10);
const ACCEPT_RETRY_MAX_DELAY: Duration = Duration::from_secs(1);
const REQUEST_BODY_BUDGET_BYTES: usize = 256 * 1024 * 1024;
const REQUEST_BODY_BUDGET_UNIT_BYTES: usize = 64 * 1024;
// serde_json trees and protocol conversion buffers live alongside the encoded
// request. Reserve a conservative multiple of the wire size so the semaphore
// represents the request's working set instead of only its first Vec<u8>.
// Once those copies are gone, the reservation shrinks to the single buffer
// still retained, and drops after that buffer is handed to the connection.
const REQUEST_MEMORY_BUDGET_MULTIPLIER: usize = 4;
const REQUEST_BODY_BUDGET_PERMITS: usize =
    REQUEST_BODY_BUDGET_BYTES / REQUEST_BODY_BUDGET_UNIT_BYTES;
// 上传结束就会交回名额。后来的请求最多等两秒，并且只在当时有空闲名额时占用，
// 不会排在一个更大的请求后面。等不到就返回 503，连接不会被长时间占住。
const REQUEST_BODY_BUDGET_WAIT: Duration = Duration::from_secs(2);
const MAX_ROUTE_BINDINGS: usize = 4096;
const MAX_UPSTREAM_WEBSOCKET_BACKOFFS: usize = 128;
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(30);
const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
// 流式网关常把响应头留到首个 token。60 秒只覆盖正文离开本机发送缓冲之后的
// 首字等待。同对话切换模型会重放整段历史，HTTP/2 窗口和内核发送缓冲可以在
// 网关收齐之前就把正文取走；若从取走起只等 60 秒，会在网关侧首字（高思考大约
// 三十秒）之前用完。本地记成 504 后 Codex 收不到终态，界面就停在思考。
// 仍在缓冲中的传输由 response_header_timeout 按正文大小加到这个期限上。
const UPSTREAM_RESPONSE_HEADER_TIMEOUT: Duration = Duration::from_secs(60);
// 正文被协议栈取走后，按这个上行速率估算它还要多久才到达网关。
const BUFFERED_UPLOAD_BYTES_PER_SEC: u64 = 64 * 1024;
// A non-streaming upstream may not send response headers until generation is
// complete, so its header wait is also the model's total generation budget.
const UPSTREAM_NON_STREAM_RESPONSE_HEADER_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const UPSTREAM_READ_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const UPSTREAM_RESPONSE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
// 压缩请求在写出下游响应前要等上游完整生成并通过校验，等待期间下游收不到任何
// 事件。Codex 客户端默认只容忍 5 分钟流空闲，运行时会按这个预算放宽其等待期限，
// 覆盖响应头等待加上响应体读取的最坏情况，再留出请求排队与写回的余量。
pub(crate) const COMPACTION_CLIENT_STREAM_IDLE_TIMEOUT: Duration = UPSTREAM_RESPONSE_TIMEOUT
    .saturating_add(UPSTREAM_NON_STREAM_RESPONSE_HEADER_TIMEOUT)
    .saturating_add(Duration::from_secs(3 * 60));
const DOWNSTREAM_WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const UPSTREAM_HTTP_POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const UPSTREAM_HTTP2_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);
const UPSTREAM_HTTP2_KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(10);
// h2 从 0.4.16 起对连接级的小 DATA 帧记账，预算取连接窗口的一半。自适应窗口
// 会把初始连接窗口重置为 65535，预算随之只剩 32 KiB，逐 token 输出的 SSE
// 上游会被判成 DATA 帧洪水，h2 主动发送 GOAWAY 断开连接，现象是上游返回 200
// 之后读取中断。改用固定窗口把预算抬到 MiB 级；窗口只是流量控制信用额度，
// 不是预先分配的内存。撤销条件：h2 开放预算配置，或上游不再拆出大量小帧。
const UPSTREAM_HTTP2_INITIAL_STREAM_WINDOW_BYTES: u32 = 8 * 1024 * 1024;
const UPSTREAM_HTTP2_INITIAL_CONNECTION_WINDOW_BYTES: u32 = 16 * 1024 * 1024;
const UPSTREAM_TCP_KEEPALIVE_IDLE: Duration = Duration::from_secs(15);
const UPSTREAM_TCP_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const UPSTREAM_TCP_KEEPALIVE_RETRIES: u32 = 3;
const UPSTREAM_WEBSOCKET_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const UPSTREAM_WEBSOCKET_UNSUPPORTED_TTL: Duration = Duration::from_secs(60 * 60);
const UPSTREAM_WEBSOCKET_BACKOFF_STEPS: [Duration; 4] = [
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
    Duration::from_secs(60),
];
const UPSTREAM_WEBSOCKET_HANDSHAKE_TIMEOUT_BACKOFF_STEPS: [Duration; 3] = [
    Duration::from_secs(15),
    Duration::from_secs(60),
    Duration::from_secs(180),
];
const UPSTREAM_WEBSOCKET_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(25);
const UPSTREAM_WEBSOCKET_PONG_TIMEOUT: Duration = Duration::from_secs(10);
const UPSTREAM_WEBSOCKET_MAX_REUSE_AGE: Duration = Duration::from_secs(55 * 60);
const RESPONSES_WEBSOCKET_BETA: &str = "responses_websockets=2026-02-06";
const RESPONSES_WEBSOCKET_PATHS: [&str; 2] = ["/v1/responses", "/responses"];

// 原生会话的临时地址不能用于控制台、账号或日志接口。
fn native_inference_path(path: &str) -> Option<(&str, &'static str)> {
    let (token, endpoint) = path.strip_prefix("/v1/native/")?.split_once('/')?;
    let path = match endpoint {
        "responses" => "/v1/responses",
        "responses/compact" => "/v1/responses/compact",
        "images/generations" => "/v1/images/generations",
        "images/edits" => "/v1/images/edits",
        _ => return None,
    };
    Some((token, path))
}

fn responses_websocket_path(path: &str) -> bool {
    RESPONSES_WEBSOCKET_PATHS.contains(&path)
        || matches!(native_inference_path(path), Some((_, "/v1/responses")))
}
const REQUEST_LOG_PAGE_PATH: &str = "/codey/request-logs";
const REQUEST_LOG_SCRIPT_PATH: &str = "/codey/request-logs.js";
const REQUEST_LOG_ICON_PATH: &str = "/codey/request-logs-icon.png";
const REQUEST_LOG_SCRIPT: &str = include_str!("../../../dist-overlay/codey-request-logs.js");
const REQUEST_LOG_ICON: &[u8] = include_bytes!("../../icons/favicon.png");
const REQUEST_LOG_PAGE: &str = r#"<!doctype html>
<html lang="zh-CN">
<head><meta charset="UTF-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="/codey/request-logs-icon.png"><title>Codey 请求日志</title></head>
<body><div id="root"></div><script src="/codey/request-logs.js"></script></body>
</html>"#;
#[cfg(not(test))]
const ROUTER_SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(test)]
const ROUTER_SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_millis(100);

tokio::task_local! {
    static ROUTER_REQUEST_ID: String;
    static ROUTER_REQUEST_STARTED_AT: Instant;
}

// The router used to be one 18.7K-line file. Each submodule owns one concern
// and exposes `pub(crate)` items; the glob re-exports keep every existing
// `local_router::…` path (and the `use super::*` inside submodules) working.
mod adapt;
mod anthropic_request;
mod auth;
mod chat_request;
mod chat_tools;
mod collaboration_alias;
mod compaction;
mod concurrency;
mod downstream;
mod errors;
mod execution;
mod http;
mod lifecycle;
mod native_history;
mod native_response_fix;
#[cfg(test)]
pub(crate) mod plugin_transport;
#[cfg(not(test))]
mod plugin_transport;
mod portable_compaction;
mod portable_history;
mod rejected_reasoning;
mod request_log_tap;
mod request_meta;
mod request_preparation;
mod resource_budget;
mod response_delivery;
mod response_failure;
mod responses;
mod server;
mod sse;
mod sse_anthropic;
mod sse_chat;
mod sse_responses;
mod steering;
mod tool_manifest;
mod upstream;
mod upstream_response;
mod websocket;
mod websocket_context;
mod websocket_ingress;
mod websocket_tls;
mod xai;

pub(crate) use adapt::*;
pub(crate) use anthropic_request::*;
pub(crate) use auth::*;
pub(crate) use chat_request::*;
pub(crate) use chat_tools::*;
pub(crate) use collaboration_alias::*;
pub(crate) use compaction::*;
pub(crate) use concurrency::*;
pub(crate) use downstream::*;
pub(crate) use errors::*;
use execution::*;
pub(crate) use http::*;
use lifecycle::*;
pub(crate) use native_history::*;
pub(crate) use native_response_fix::*;
pub(crate) use portable_compaction::*;
pub(crate) use portable_history::*;
pub(crate) use rejected_reasoning::*;
pub(crate) use request_log_tap::*;
pub(crate) use request_meta::*;
use request_preparation::*;
pub(crate) use resource_budget::*;
use response_delivery::*;
pub(crate) use response_failure::*;
pub(crate) use server::*;
pub(crate) use sse::*;
pub(crate) use sse_anthropic::*;
pub(crate) use sse_chat::*;
pub(crate) use sse_responses::*;
pub(crate) use steering::*;
use tool_manifest::*;
pub(crate) use upstream::*;
pub(crate) use upstream_response::*;
pub(crate) use websocket::*;
pub(crate) use websocket_context::*;
pub(crate) use websocket_ingress::*;
pub(crate) use websocket_tls::shared_client_config;
pub(crate) use xai::*;

pub(crate) async fn load_runtime_context_metadata()
-> BTreeMap<String, serde_json::Map<String, Value>> {
    let home = crate::codex_config::codex_home().to_path_buf();
    match tokio::task::spawn_blocking(move || crate::model_catalog::runtime_context_metadata(&home))
        .await
    {
        Ok(metadata) => metadata,
        Err(error) => {
            record_router_failure_nonblocking(
                "local_router_context_metadata_load_failed",
                "load_runtime_context_metadata",
                error.to_string(),
                json!({ "requestId": current_router_request_id() }),
            );
            BTreeMap::new()
        }
    }
}

#[cfg(test)]
pub(crate) fn test_http_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder().tls_built_in_root_certs(false)
}

#[cfg(test)]
pub(crate) fn test_http_client() -> reqwest::Client {
    test_http_client_builder()
        .no_proxy()
        .build()
        .expect("build loopback test HTTP client")
}

#[cfg(test)]
#[path = "../local_router_bench.rs"]
mod latency_bench;

#[cfg(test)]
#[path = "../local_router_stability_tests.rs"]
mod stability_tests;

#[cfg(test)]
#[path = "../local_router_tail_tests.rs"]
mod tail_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod compaction_tests;

#[cfg(test)]
mod safety_tests;

#[cfg(test)]
mod header_tests;

#[cfg(test)]
mod lifecycle_tests;

#[cfg(test)]
mod retry_contract_tests;
