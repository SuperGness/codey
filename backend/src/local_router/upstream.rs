use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpstreamProtocol {
    OpenAiResponses,
    OpenAiChatCompletions,
    AnthropicMessages,
}

impl UpstreamProtocol {
    pub(crate) fn from_profile(official_account: bool, upstream_protocol: &str) -> Self {
        if official_account {
            return Self::OpenAiResponses;
        }
        match upstream_protocol {
            UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS => Self::OpenAiChatCompletions,
            UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES => Self::AnthropicMessages,
            UPSTREAM_PROTOCOL_OPENAI_RESPONSES => Self::OpenAiResponses,
            _ => Self::OpenAiResponses,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::OpenAiResponses => "OpenAI Responses",
            Self::OpenAiChatCompletions => "OpenAI Chat Completions",
            Self::AnthropicMessages => "Anthropic Messages",
        }
    }

    pub(crate) fn endpoint_label(self) -> &'static str {
        match self {
            Self::OpenAiResponses => "API URL",
            Self::OpenAiChatCompletions => "Chat Completions API URL",
            Self::AnthropicMessages => "Anthropic Messages API URL",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProtocolBridge {
    NativeResponses,
    ResponsesToChatCompletions,
    ResponsesToAnthropicMessages,
}

impl ProtocolBridge {
    pub(crate) fn from_upstream_protocol(protocol: UpstreamProtocol) -> Self {
        match protocol {
            UpstreamProtocol::OpenAiResponses => Self::NativeResponses,
            UpstreamProtocol::OpenAiChatCompletions => Self::ResponsesToChatCompletions,
            UpstreamProtocol::AnthropicMessages => Self::ResponsesToAnthropicMessages,
        }
    }

    pub(crate) fn upstream_protocol(self) -> UpstreamProtocol {
        match self {
            Self::NativeResponses => UpstreamProtocol::OpenAiResponses,
            Self::ResponsesToChatCompletions => UpstreamProtocol::OpenAiChatCompletions,
            Self::ResponsesToAnthropicMessages => UpstreamProtocol::AnthropicMessages,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::NativeResponses => "Responses passthrough",
            Self::ResponsesToChatCompletions => "Responses -> Chat Completions",
            Self::ResponsesToAnthropicMessages => "Responses -> Anthropic Messages",
        }
    }

    pub(crate) fn convert_responses_body(
        self,
        body: &Value,
    ) -> Result<Option<ConvertedResponsesRequest>> {
        match self {
            Self::NativeResponses => Ok(None),
            Self::ResponsesToChatCompletions => {
                responses_to_chat_completions_request(body).map(Some)
            }
            Self::ResponsesToAnthropicMessages => {
                responses_to_anthropic_messages_request(body).map(Some)
            }
        }
    }

    pub(crate) fn can_collect_streamed_response(self) -> bool {
        matches!(
            self,
            Self::ResponsesToChatCompletions | Self::ResponsesToAnthropicMessages
        )
    }
}

pub(crate) fn is_hop_by_hop_header(name: &str) -> bool {
    [
        "host",
        "content-length",
        "connection",
        "proxy-connection",
        "keep-alive",
        "transfer-encoding",
        "te",
        "trailer",
        "upgrade",
        "accept-encoding",
    ]
    .iter()
    .any(|blocked| name.eq_ignore_ascii_case(blocked))
}

pub(crate) fn starts_with_ignore_ascii_case(value: &str, prefix: &str) -> bool {
    value
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// 上游响应头除传输层头外原样透传给下游客户端。Codex 依赖其中的
/// 端到端响应头（如 `x-codex-turn-state` 粘性路由令牌），丢弃它们会改变
/// 官方客户端行为。content-type 由转发逻辑自行写出；x-codey-* 由本地路由
/// 自己管理，不接受上游伪造。
pub(crate) fn should_forward_upstream_response_header(name: &str) -> bool {
    !(is_hop_by_hop_header(name)
        || name.eq_ignore_ascii_case(CONTENT_TYPE.as_str())
        || starts_with_ignore_ascii_case(name, "x-codey-"))
}

pub(crate) fn is_sse_content_type(value: &str) -> bool {
    const SSE_CONTENT_TYPE: &[u8] = b"text/event-stream";
    value
        .as_bytes()
        .windows(SSE_CONTENT_TYPE.len())
        .any(|candidate| candidate.eq_ignore_ascii_case(SSE_CONTENT_TYPE))
}

pub(crate) fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0_u8, |difference, (left, right)| {
            difference | (*left ^ *right)
        })
        == 0
}

pub(crate) fn current_router_request_id() -> Option<String> {
    ROUTER_REQUEST_ID
        .try_with(|request_id| request_id.clone())
        .ok()
}

pub(crate) fn current_router_request_started_at() -> Option<Instant> {
    ROUTER_REQUEST_STARTED_AT
        .try_with(|started_at| *started_at)
        .ok()
}

pub(crate) fn router_request_id_header() -> String {
    current_router_request_id()
        .map(|request_id| format!("x-codey-request-id: {request_id}\r\n"))
        .unwrap_or_default()
}

pub(crate) fn normalized_endpoint_url(base_url: &str) -> Result<reqwest::Url> {
    let mut url = crate::config::validate_outbound_api_url(base_url.trim(), "线路 API URL")
        .map_err(anyhow::Error::msg)?;
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

pub(crate) fn strip_ascii_case_suffix<'a>(value: &'a str, suffix: &str) -> Option<&'a str> {
    let prefix_len = value.len().checked_sub(suffix.len())?;
    value[prefix_len..]
        .eq_ignore_ascii_case(suffix)
        .then_some(&value[..prefix_len])
}

pub(crate) fn responses_endpoint(base_url: &str) -> Result<String> {
    let url = normalized_endpoint_url(base_url)?;
    let base = url.as_str().trim_end_matches('/');
    if strip_ascii_case_suffix(base, "/responses").is_some() {
        Ok(base.to_string())
    } else {
        Ok(format!("{base}/responses"))
    }
}

pub(crate) fn image_generation_endpoint(base_url: &str) -> Result<String> {
    let url = normalized_endpoint_url(base_url)?;
    let base = url.as_str().trim_end_matches('/');
    if strip_ascii_case_suffix(base, "/images/generations").is_some() {
        return Ok(base.to_string());
    }
    for suffix in ["/chat/completions", "/responses"] {
        if let Some(prefix) = strip_ascii_case_suffix(base, suffix) {
            return Ok(format!(
                "{}/images/generations",
                prefix.trim_end_matches('/')
            ));
        }
    }
    let last_segment = url
        .path()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    if has_version_suffix(last_segment) {
        Ok(format!("{base}/images/generations"))
    } else {
        Ok(format!("{base}/v1/images/generations"))
    }
}

pub(crate) fn responses_compact_endpoint(base_url: &str) -> Result<String> {
    let endpoint = responses_endpoint(base_url)?;
    Ok(format!("{}/compact", endpoint.trim_end_matches('/')))
}

pub(crate) fn responses_websocket_endpoint(base_url: &str) -> Result<String> {
    let endpoint = responses_endpoint(base_url)?;
    let mut url = reqwest::Url::parse(&endpoint).context("解析 Responses WebSocket URL 失败")?;
    let websocket_scheme = match url.scheme() {
        "https" => "wss",
        "http" => "ws",
        scheme => anyhow::bail!("Responses WebSocket 不支持 URL scheme {scheme}"),
    };
    url.set_scheme(websocket_scheme)
        .map_err(|_| anyhow::anyhow!("转换 Responses WebSocket URL scheme 失败"))?;
    Ok(url.to_string())
}

pub(crate) fn chat_completions_endpoint(base_url: &str) -> Result<String> {
    let url = normalized_endpoint_url(base_url)?;
    let base = url.as_str().trim_end_matches('/');
    if strip_ascii_case_suffix(base, "/chat/completions").is_some() {
        return Ok(base.to_string());
    }
    if let Some(prefix) = strip_ascii_case_suffix(base, "/responses") {
        return Ok(format!("{}/chat/completions", prefix.trim_end_matches('/')));
    }
    let last_segment = url
        .path()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    if has_version_suffix(last_segment) {
        Ok(format!("{base}/chat/completions"))
    } else {
        Ok(format!("{base}/v1/chat/completions"))
    }
}

pub(crate) fn anthropic_messages_endpoint(base_url: &str) -> Result<String> {
    let url = normalized_endpoint_url(base_url)?;
    let base = url.as_str().trim_end_matches('/');
    if strip_ascii_case_suffix(base, "/messages").is_some() {
        return Ok(base.to_string());
    }
    for suffix in ["/chat/completions", "/responses"] {
        if let Some(prefix) = strip_ascii_case_suffix(base, suffix) {
            return Ok(format!("{}/messages", prefix.trim_end_matches('/')));
        }
    }
    let last_segment = url
        .path()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    if has_version_suffix(last_segment) {
        Ok(format!("{base}/messages"))
    } else {
        Ok(format!("{base}/v1/messages"))
    }
}

pub(crate) fn prepare_upstream_url(
    protocol: UpstreamProtocol,
    base_url: &str,
) -> std::result::Result<String, String> {
    let result = match protocol {
        UpstreamProtocol::OpenAiResponses => responses_endpoint(base_url),
        UpstreamProtocol::OpenAiChatCompletions => chat_completions_endpoint(base_url),
        UpstreamProtocol::AnthropicMessages => anthropic_messages_endpoint(base_url),
    };
    result.map_err(|error| {
        let endpoint = protocol.endpoint_label();
        format!("{endpoint} 无效：{error:#}")
    })
}

pub(crate) fn prepare_upstream_compact_url(
    protocol: UpstreamProtocol,
    base_url: &str,
) -> std::result::Result<String, String> {
    if protocol == UpstreamProtocol::OpenAiResponses {
        responses_compact_endpoint(base_url)
            .map_err(|error| format!("Responses Compact API URL 无效：{error:#}"))
    } else {
        // CC Switch sends legacy compact requests through the same conversion
        // and upstream endpoint as a normal Responses request for adapted
        // Chat Completions and Anthropic routes.
        prepare_upstream_url(protocol, base_url)
    }
}

pub(crate) fn prepare_upstream_websocket_url(
    protocol: UpstreamProtocol,
    base_url: &str,
) -> std::result::Result<String, String> {
    if protocol != UpstreamProtocol::OpenAiResponses {
        return Err(format!("{} 不支持 Responses WebSocket", protocol.label()));
    }
    responses_websocket_endpoint(base_url)
        .map_err(|error| format!("Responses WebSocket API URL 无效：{error:#}"))
}

pub(crate) fn prepare_upstream_headers(
    profile: &crate::config::ProviderProfile,
    protocol: UpstreamProtocol,
) -> std::result::Result<HeaderMap, String> {
    let route_name = profile.name.trim();
    if profile.model_request_headers.len() > 128
        || profile
            .model_request_headers
            .iter()
            .map(|(name, value)| name.len() + value.len())
            .sum::<usize>()
            > 32 * 1024
    {
        return Err(format!(
            "线路「{route_name}」的请求头最多 128 个，名称和值合计不能超过 32 KiB"
        ));
    }
    let mut headers = HeaderMap::with_capacity(profile.model_request_headers.len() + 2);
    for (name, value) in &profile.model_request_headers {
        if is_hop_by_hop_header(name)
            || name.eq_ignore_ascii_case(CONTENT_ENCODING.as_str())
            || name.eq_ignore_ascii_case("proxy-authorization")
            || name.eq_ignore_ascii_case(ROUTER_AUTH_HEADER)
            || name.eq_ignore_ascii_case(ROUTE_METADATA_KEY)
            || name.eq_ignore_ascii_case(TURN_METADATA_HEADER)
            || starts_with_ignore_ascii_case(name, "sec-websocket-")
        {
            return Err(format!("线路「{route_name}」包含不允许覆盖的请求头 {name}"));
        }
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| format!("线路「{route_name}」包含非法请求头名称"))?;
        if headers.contains_key(&name) {
            return Err(format!(
                "线路「{route_name}」的请求头 {name} 重复，名称不区分大小写"
            ));
        }
        if value.len() > 8 * 1024 {
            return Err(format!("线路「{route_name}」的请求头 {name} 超过 8 KiB"));
        }
        if !value.is_empty() && value.trim().is_empty() {
            return Err(format!(
                "线路「{route_name}」的请求头 {name} 不能只包含空白；请用 null 删除"
            ));
        }
        if name == reqwest::header::ACCEPT && value.is_empty() {
            return Err(format!(
                "线路「{route_name}」不能删除 Accept；HTTP 客户端要求保留默认值"
            ));
        }
        if name == CONTENT_TYPE && !value.eq_ignore_ascii_case("application/json") {
            return Err(format!(
                "线路「{route_name}」的 Content-Type 必须为 application/json"
            ));
        }
        if profile.official_account && (name == AUTHORIZATION || name == CHATGPT_ACCOUNT_ID_HEADER)
        {
            return Err(format!(
                "线路「{route_name}」的 {name} 由官方登录态管理，不允许覆盖"
            ));
        }
        // 精确空字符串保留为删除标记，随后合并时再移除默认值和转发值。
        let mut value = HeaderValue::from_str(value)
            .map_err(|_| format!("线路「{route_name}」的请求头 {name} 包含非法值"))?;
        value.set_sensitive(is_sensitive_upstream_header(name.as_str()));
        headers.insert(name, value);
    }

    let has_custom_authorization = headers
        .get(AUTHORIZATION)
        .is_some_and(|value| !value.is_empty());
    if protocol == UpstreamProtocol::AnthropicMessages && has_custom_authorization {
        return Err(format!(
            "线路「{route_name}」使用 Anthropic Messages 时不允许配置 Authorization；请使用该线路的 Key 字段或 x-api-key"
        ));
    }
    if !profile.official_account && !profile.api_key.trim().is_empty() {
        let header_name = if protocol == UpstreamProtocol::AnthropicMessages {
            HeaderName::from_static("x-api-key")
        } else {
            AUTHORIZATION
        };
        // 凭据以线路 Key 为准：空值移除标记不会抑制它，只有非空覆盖才能替换。
        let has_custom_credential = headers
            .get(&header_name)
            .is_some_and(|value| !value.is_empty());
        if !has_custom_credential {
            let header_value = if protocol == UpstreamProtocol::AnthropicMessages {
                profile.api_key.trim().to_string()
            } else {
                format!("Bearer {}", profile.api_key.trim())
            };
            let mut value = HeaderValue::from_str(&header_value)
                .map_err(|_| format!("线路「{route_name}」的 API Key 格式无效"))?;
            value.set_sensitive(true);
            headers.insert(header_name, value);
        }
    }
    if protocol == UpstreamProtocol::AnthropicMessages
        && headers
            .get(HeaderName::from_static("anthropic-version"))
            .is_none_or(|value| value.is_empty())
    {
        headers.insert(
            HeaderName::from_static("anthropic-version"),
            HeaderValue::from_static("2023-06-01"),
        );
    }
    Ok(headers)
}

pub(crate) fn apply_upstream_headers(headers: &mut HeaderMap, overrides: &HeaderMap) {
    for (name, value) in overrides {
        if value.is_empty() {
            headers.remove(name);
        } else {
            headers.insert(name, value.clone());
        }
    }
}

pub(crate) fn is_sensitive_upstream_header(name: &str) -> bool {
    // 线路可以自定义任意请求头，固定名单挡不住 `api-key`（Azure）、
    // `x-goog-api-key`、`x-auth-token` 这类名单外的凭证头，因此除名单外再按
    // 名称特征判断，避免密钥明文写入请求日志。
    let name = name.to_ascii_lowercase();
    matches!(
        name.as_str(),
        "authorization"
            | "proxy-authorization"
            | "cookie"
            | "x-api-key"
            | "x-oai-attestation"
            | "x-codex-turn-state"
            | "x-tenant"
            | "x-codey-router-token"
            | "sec-websocket-key"
    ) || [
        "key",
        "token",
        "secret",
        "auth",
        "cookie",
        "password",
        "credential",
        "signature",
    ]
    .iter()
    .any(|marker| name.contains(marker))
}

pub(crate) fn has_version_suffix(segment: &str) -> bool {
    segment
        .strip_prefix('v')
        .or_else(|| segment.strip_prefix('V'))
        .is_some_and(|version| version.chars().next().is_some_and(|ch| ch.is_ascii_digit()))
}

#[derive(Clone, Debug)]
pub(crate) struct ConvertedResponsesRequest {
    pub(crate) body: Value,
    pub(crate) tool_bridge: ResponsesToolBridge,
    /// 与转换后仍缺少 `reasoning_content` 的 assistant 消息一一对应。
    /// `Some` 是该回合可回放的摘要，`None` 表示重试时只能补占位。
    /// 只保留这段文本，不保留第二份请求正文。
    pub(crate) chat_reasoning_summaries: Vec<Option<String>>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ResponsesToolBridge {
    pub(crate) upstream_to_response: HashMap<String, ResponsesToolName>,
    pub(crate) response_to_upstream: HashMap<ResponsesToolName, String>,
    pub(crate) has_namespace_tools: bool,
    pub(crate) has_custom_tools: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ResponsesToolKind {
    Function,
    Custom,
    ToolSearch,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ResponsesToolName {
    pub(crate) kind: ResponsesToolKind,
    pub(crate) namespace: Vec<String>,
    pub(crate) name: String,
}

impl ResponsesToolName {
    pub(crate) fn plain(name: &str) -> Self {
        Self {
            kind: ResponsesToolKind::Function,
            namespace: Vec::new(),
            name: name.to_string(),
        }
    }

    pub(crate) fn custom_in_namespace(namespace: &[String], name: &str) -> Self {
        Self {
            kind: ResponsesToolKind::Custom,
            namespace: namespace.to_vec(),
            name: name.to_string(),
        }
    }

    pub(crate) fn tool_search() -> Self {
        Self {
            kind: ResponsesToolKind::ToolSearch,
            namespace: Vec::new(),
            name: "tool_search".to_string(),
        }
    }

    pub(crate) fn is_custom(&self) -> bool {
        self.kind == ResponsesToolKind::Custom
    }

    pub(crate) fn is_function(&self) -> bool {
        self.kind == ResponsesToolKind::Function
    }

    pub(crate) fn is_tool_search(&self) -> bool {
        self.kind == ResponsesToolKind::ToolSearch
    }

    pub(crate) fn namespace_string(&self) -> Option<String> {
        (!self.namespace.is_empty()).then(|| self.namespace.join("."))
    }

    pub(crate) fn insert_response_fields(&self, object: &mut serde_json::Map<String, Value>) {
        if self.is_tool_search() {
            object.remove("name");
            object.remove("namespace");
            object.insert("execution".to_string(), Value::String("client".to_string()));
            return;
        }
        object.insert("name".to_string(), Value::String(self.name.clone()));
        if let Some(namespace) = self.namespace_string() {
            object.insert("namespace".to_string(), Value::String(namespace));
        } else {
            object.remove("namespace");
        }
    }
}

impl ResponsesToolBridge {
    pub(crate) fn upstream_name_for_call(
        &mut self,
        tool_name: &ResponsesToolName,
    ) -> Result<String> {
        if let Some(upstream_name) = self.response_to_upstream.get(tool_name) {
            return Ok(upstream_name.clone());
        }
        // 压缩请求和后续轮次可能不再携带工具声明，历史 function_call 仍会
        // 引用当时声明过的 namespace 或 custom 工具。展开名称只由 namespace
        // 和叶子名决定，这里按同一规则重建，并登记双向映射供响应还原。
        let upstream_name = if tool_name.is_function() && tool_name.namespace.is_empty() {
            tool_name.name.clone()
        } else if tool_name.is_function() {
            namespaced_upstream_tool_name(&tool_name.namespace, &tool_name.name)
        } else if tool_name.is_custom() {
            custom_upstream_tool_name(&tool_name.namespace, &tool_name.name)
        } else {
            TOOL_SEARCH_UPSTREAM_TOOL_NAME.to_string()
        };
        if let Some(existing) = self.upstream_to_response.get(&upstream_name)
            && existing != tool_name
        {
            anyhow::bail!("重建的桥接名称 {upstream_name} 与当前请求中的其他工具冲突");
        }
        self.has_namespace_tools |= tool_name.is_function() && !tool_name.namespace.is_empty();
        self.has_custom_tools |= tool_name.is_custom();
        self.upstream_to_response
            .insert(upstream_name.clone(), tool_name.clone());
        self.response_to_upstream
            .insert(tool_name.clone(), upstream_name.clone());
        Ok(upstream_name)
    }

    fn upstream_name_without_dsml_suffix<'a>(
        &self,
        upstream_name: &'a str,
        final_name: bool,
    ) -> Result<Option<&'a str>> {
        // 部分上游会把 DSML 参数结束标签及后续内容拼进 function.name。
        // 只还原已登记的 namespace function 和已确认的标签，不猜测名称或参数。
        const DSML_PARAMETER_END: &str = "</｜｜DSML｜｜ parameter>";
        if self.upstream_to_response.contains_key(upstream_name) {
            return Ok(Some(upstream_name));
        }
        let Some((name, _)) = upstream_name.split_once('<') else {
            return Ok(Some(upstream_name));
        };
        if !self
            .upstream_to_response
            .get(name)
            .is_some_and(|tool_name| tool_name.is_function() && !tool_name.namespace.is_empty())
        {
            return Ok(Some(upstream_name));
        }
        let suffix = &upstream_name[name.len()..];
        if suffix.starts_with(DSML_PARAMETER_END) {
            return Ok(Some(name));
        }
        if !final_name && DSML_PARAMETER_END.starts_with(suffix) {
            return Ok(None);
        }
        anyhow::bail!(
            "上游工具名称后包含未知或不完整的 DSML 标记，请检查 function.name 与参数的分隔"
        );
    }

    pub(crate) fn restore_upstream_name(&self, upstream_name: &str) -> Result<ResponsesToolName> {
        let upstream_name = self
            .upstream_name_without_dsml_suffix(upstream_name, true)?
            .expect("final tool name cannot be pending");
        if let Some(tool_name) = self.upstream_to_response.get(upstream_name) {
            return Ok(tool_name.clone());
        }
        if self.has_namespace_tools && looks_like_namespace_upstream_name(upstream_name) {
            anyhow::bail!(
                "上游返回了未知的 namespace function 名称，请检查是否与请求中的工具声明一致"
            );
        }
        if self.has_custom_tools && looks_like_custom_upstream_name(upstream_name) {
            anyhow::bail!(
                "上游返回了未知的 custom function 名称，请检查是否与请求中的工具声明一致"
            );
        }
        Ok(ResponsesToolName::plain(upstream_name))
    }

    pub(crate) fn restore_stream_upstream_name(
        &self,
        upstream_name: &str,
        final_name: bool,
    ) -> Result<Option<ResponsesToolName>> {
        let Some(restored_name) =
            self.upstream_name_without_dsml_suffix(upstream_name, final_name)?
        else {
            return Ok(None);
        };
        // 完整标签已经确定名称边界，不再等待名称相同开头的其他工具。
        let final_name = final_name || restored_name.len() != upstream_name.len();
        let upstream_name = restored_name;
        if let Some(tool_name) = self.upstream_to_response.get(upstream_name) {
            if !final_name
                && self.upstream_to_response.keys().any(|known| {
                    known.len() > upstream_name.len() && known.starts_with(upstream_name)
                })
            {
                return Ok(None);
            }
            return Ok(Some(tool_name.clone()));
        }
        if !final_name
            && self
                .upstream_to_response
                .keys()
                .any(|known| known.starts_with(upstream_name))
        {
            return Ok(None);
        }
        if self.has_namespace_tools && could_be_namespace_upstream_name(upstream_name) {
            if final_name {
                anyhow::bail!(
                    "上游返回了未知的 namespace function 名称，请检查是否与请求中的工具声明一致"
                );
            }
            return Ok(None);
        }
        if self.has_custom_tools && could_be_custom_upstream_name(upstream_name) {
            if final_name {
                anyhow::bail!(
                    "上游返回了未知的 custom function 名称，请检查是否与请求中的工具声明一致"
                );
            }
            return Ok(None);
        }
        Ok(Some(ResponsesToolName::plain(upstream_name)))
    }
}
