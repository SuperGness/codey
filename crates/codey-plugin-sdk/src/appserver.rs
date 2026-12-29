//! 本地路由 app-server 的 JSON 协议类型；不提供 HTTP 客户端或认证授权。
//! 请求和响应都使用 `codey.appserver.v1`。
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub const CAPABILITY: &str = "appserver.call.v1";
pub const SCHEMA: &str = "codey.appserver.v1";

/// 已开放的 app-server 方法。未列入的调用不会执行，也不会启动共享进程。
pub const METHODS: &[&str] = &[];

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    pub schema: String,
    pub call: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Map<String, Value>>,
}

impl Request {
    /// 不传目标只探测实例；读取指定尝试必须同时指定原实例。
    pub fn desktop_evidence(target: Option<DesktopTarget>) -> Self {
        Self {
            schema: SCHEMA.into(),
            call: "codey://getDesktopEvidence".into(),
            params: target.map(|target| {
                Map::from_iter([
                    ("endpoint".into(), target.endpoint.into()),
                    ("attemptId".into(), target.attempt_id.into()),
                ])
            }),
        }
    }

    /// 构造无需参数的任务数量查询；此类型不负责 HTTP 连接或认证。
    pub fn get_tasks() -> Self {
        Self {
            schema: SCHEMA.into(),
            call: "codey://getTasks".into(),
            params: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    Tasks,
    DesktopEvidence(Option<DesktopTarget>),
    Method {
        method: String,
        params: Map<String, Value>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCounts {
    pub running: u32,
    pub failed: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DesktopTarget {
    pub endpoint: String,
    pub attempt_id: String,
}

/// 由宿主在受管中继上关联，不接受查询方提交的回执或配置。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Dispatch {
    pub endpoint: String,
    pub attempt_id: String,
    pub thread_id: String,
    pub turn_id: String,
    pub sequence: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionContext {
    pub cwd: String,
    pub host_id: String,
    pub project_id: String,
    pub root_paths: Vec<String>,
    pub model_provider: String,
    pub model: String,
    pub reasoning_effort: String,
}

impl ExecutionContext {
    /// 本机观察和预期目标使用同一套完整性约束，根目录顺序不参与匹配。
    pub fn normalize_local(mut self) -> Option<Self> {
        use std::path::Path;
        self.root_paths.sort();
        (self.host_id == "local"
            && Path::new(&self.cwd).is_absolute()
            && !self.project_id.trim().is_empty()
            && !self.model_provider.trim().is_empty()
            && !self.model.trim().is_empty()
            && !self.reasoning_effort.trim().is_empty()
            && !self.root_paths.is_empty()
            && self.root_paths.iter().all(|p| Path::new(p).is_absolute())
            && self.root_paths.windows(2).all(|pair| pair[0] != pair[1]))
        .then_some(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalStart {
    #[serde(flatten)]
    pub binding: Dispatch,
    #[serde(flatten)]
    pub context: ExecutionContext,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadStatus {
    pub r#type: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopThread {
    pub id: String,
    pub status: ThreadStatus,
    #[serde(flatten)]
    pub context: ExecutionContext,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirstTurn {
    pub id: String,
    pub attempt_id: String,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopView {
    pub endpoint: String,
    pub sequence: u64,
    pub thread: DesktopThread,
    pub first_turn: FirstTurn,
}

/// 中继输入端看到的同一标记下的请求次数，不含回执或查询，也不代表子进程已受理。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservedCalls {
    pub thread_start: u64,
    pub turn_start: u64,
}

/// 仅返回观察资料。调用方还须核对原端点、调用审计和预期工作区，不能据此重派。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopEvidence {
    pub endpoint: Option<String>,
    pub conflict: bool,
    /// 未观察到该标记时为 None，不能解释为客户端未发送。
    pub observed_calls: Option<ObservedCalls>,
    pub dispatch: Option<Dispatch>,
    pub local_start: Option<LocalStart>,
    pub view: Option<DesktopView>,
}

impl DesktopEvidence {
    /// 核对原桌面、目标首轮及预期配置。调用方仍须独立确认调用审计，不能据此重派。
    pub fn matches_target(
        &self,
        target: &DesktopTarget,
        thread_id: &str,
        turn_id: &str,
        expected: &ExecutionContext,
    ) -> bool {
        let (Some(d), Some(start), Some(view)) = (&self.dispatch, &self.local_start, &self.view)
        else {
            return false;
        };
        let Some(expected) = expected.clone().normalize_local() else {
            return false;
        };
        !self.conflict
            && self.observed_calls
                == Some(ObservedCalls {
                    thread_start: 1,
                    turn_start: 1,
                })
            && !target.endpoint.trim().is_empty()
            && valid_attempt_id(&target.attempt_id)
            && !thread_id.trim().is_empty()
            && !turn_id.trim().is_empty()
            && self.endpoint.as_ref() == Some(&target.endpoint)
            && d.endpoint == target.endpoint
            && d.attempt_id == target.attempt_id
            && d.thread_id == thread_id
            && d.turn_id == turn_id
            && start.binding.endpoint == d.endpoint
            && start.binding.attempt_id == d.attempt_id
            && start.binding.thread_id == d.thread_id
            && start.binding.turn_id == d.turn_id
            && start.context.clone().normalize_local().as_ref() == Some(&expected)
            && view.endpoint == d.endpoint
            && view.sequence > d.sequence
            && view.thread.id == thread_id
            && view.thread.status.r#type == "active"
            && view.thread.context.clone().normalize_local().as_ref() == Some(&expected)
            && view.first_turn.id == turn_id
            && view.first_turn.attempt_id == d.attempt_id
            && view.first_turn.status == "inProgress"
    }
}

pub fn parse(bytes: &[u8]) -> Result<Call, String> {
    // 保留旧版 Option<Map> 对显式 null 的兼容，仅在桌面证据分支区分它。
    let raw: Value = serde_json::from_slice(bytes).map_err(|_| schema_error())?;
    let request: Request = serde_json::from_value(raw.clone()).map_err(|_| schema_error())?;
    if request.schema != SCHEMA {
        return Err(schema_error());
    }
    let Some(uri) = request.call.strip_prefix("codey://") else {
        return Err(schema_error());
    };
    let params_was_null = raw.get("params").is_some_and(Value::is_null);
    parse_uri(uri, request.params, params_was_null)
}

pub fn allowed_method(method: &str) -> bool {
    METHODS.contains(&method) && method_name_is_safe(method)
}

fn parse_uri(
    path: &str,
    params: Option<Map<String, Value>>,
    params_was_null: bool,
) -> Result<Call, String> {
    if path.is_empty() || path.contains(['?', '#', ' ', '\\']) {
        return Err(schema_error());
    }
    if path == "getDesktopEvidence" {
        if params_was_null {
            return Err(schema_error());
        }
        let Some(params) = params else {
            return Ok(Call::DesktopEvidence(None));
        };
        let target: DesktopTarget =
            serde_json::from_value(Value::Object(params)).map_err(|_| schema_error())?;
        if target.endpoint.trim().is_empty() || !valid_attempt_id(&target.attempt_id) {
            return Err(schema_error());
        }
        return Ok(Call::DesktopEvidence(Some(target)));
    }
    if path == "getTasks" {
        if params.is_some() {
            return Err(schema_error());
        }
        return Ok(Call::Tasks);
    }
    let Some(method) = path.strip_prefix("appServer/") else {
        return Err(schema_error());
    };
    if !allowed_method(method) {
        return Err(schema_error());
    }
    Ok(Call::Method {
        method: method.to_string(),
        params: params.unwrap_or_default(),
    })
}

pub fn valid_attempt_id(id: &str) -> bool {
    (1..=96).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

fn method_name_is_safe(method: &str) -> bool {
    let mut chars = method.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    method.len() <= 80
        && first.is_ascii_alphabetic()
        && method != "initialize"
        && !method.contains("..")
        && !method.starts_with('/')
        && !method.contains("//")
        && chars.all(|char| char.is_ascii_alphanumeric() || matches!(char, '/' | '_' | '-' | '.'))
}

pub fn success(result: impl Serialize) -> Value {
    json!({
        "schema": SCHEMA,
        "result": result,
    })
}

pub fn failure(message: impl AsRef<str>) -> Value {
    json!({
        "schema": SCHEMA,
        "error": { "message": message.as_ref() },
    })
}

fn schema_error() -> String {
    "请求不符合 codey.appserver.v1".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_request_round_trips_and_result_decodes() {
        let request = Request::get_tasks();
        let bytes = serde_json::to_vec(&request).unwrap();
        assert_eq!(parse(&bytes).unwrap(), Call::Tasks);
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(value.get("params").is_none());
        let response = success(TaskCounts {
            running: 2,
            failed: 1,
        });
        let counts: TaskCounts = serde_json::from_value(response["result"].clone()).unwrap();
        assert_eq!(
            counts,
            TaskCounts {
                running: 2,
                failed: 1
            }
        );
    }

    #[test]
    fn task_request_keeps_explicit_null_params_compatible() {
        let bytes = br#"{"schema":"codey.appserver.v1","call":"codey://getTasks","params":null}"#;
        assert_eq!(parse(bytes).unwrap(), Call::Tasks);
        let request: Request = serde_json::from_slice(bytes).unwrap();
        assert!(request.params.is_none());
    }

    #[test]
    fn desktop_evidence_only_accepts_a_probe_or_an_exact_target() {
        let target = DesktopTarget {
            endpoint: "desktop".into(),
            attempt_id: "attempt-1".into(),
        };
        for query in [None, Some(target)] {
            let request = Request::desktop_evidence(query.clone());
            let bytes = serde_json::to_vec(&request).unwrap();
            assert_eq!(parse(&bytes).unwrap(), Call::DesktopEvidence(query));
        }
        for params in [
            Value::Null,
            json!({}),
            json!({"endpoint":"desktop"}),
            json!({"attemptId":"attempt-1"}),
            json!({"endpoint":" ","attemptId":"attempt-1"}),
            json!({"endpoint":"desktop","attemptId":"a/b"}),
            json!({"endpoint":"desktop","attemptId":"a".repeat(97)}),
            json!({"endpoint":"desktop","attemptId":"a","dispatch":{}}),
        ] {
            let mut request = json!(Request::desktop_evidence(None));
            request["params"] = params;
            assert!(parse(&serde_json::to_vec(&request).unwrap()).is_err());
        }
        for method in ["thread/start", "turn/start", "thread/read"] {
            let mut request = Request::desktop_evidence(None);
            request.call = format!("codey://appServer/{method}");
            assert!(parse(&serde_json::to_vec(&request).unwrap()).is_err());
        }
        let schema: Value =
            serde_json::from_str(include_str!("../schema/appserver.v1.json")).unwrap();
        assert_eq!(
            schema["oneOf"][1]["properties"]["call"]["const"],
            "codey://getDesktopEvidence"
        );
    }

    #[test]
    fn schema_accepts_listed_calls_only() {
        let tasks = parse(br#"{"schema":"codey.appserver.v1","call":"codey://getTasks"}"#).unwrap();
        assert_eq!(tasks, Call::Tasks);
        assert!(parse(br#"codey://getTasks"#).is_err());
        assert!(
            parse(br#"{"schema":"codey.appserver.v1","call":"codey://getTasks","params":{}}"#,)
                .is_err()
        );
        assert!(
            parse(
                br#"{"schema":"codey.appserver.v1","call":"codey://appServer/thread/list","params":{"limit":1}}"#,
            )
            .is_err()
        );
        assert!(
            parse(br#"{"schema":"codey.appserver.v1","call":"codey://getTasks","token":"secret"}"#)
                .is_err()
        );
        assert!(parse(br#"{"schema":"codey.appserver.v1","call":{"type":"tasks"}}"#).is_err());
        assert!(METHODS.is_empty());
        assert!(!allowed_method("thread/list"));
        assert!(!allowed_method("initialize"));
        let published = include_str!("../schema/appserver.v1.json");
        assert!(published.contains("\"const\": \"codey://getTasks\""));
        assert!(!published.contains("appServer/"));
    }
}
