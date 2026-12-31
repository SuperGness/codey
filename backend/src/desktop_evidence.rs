//! 只观察受管桌面中继。请求只提供关联键，执行上下文只能来自子进程输出。
mod exchange;
#[cfg(windows)]
pub(crate) mod pipe;
#[cfg(test)]
mod tests;

use codey_plugin_sdk::appserver::{
    DesktopEvidence, DesktopThread, DesktopView, Dispatch, ExecutionContext, FirstTurn, LocalStart,
    ObservedCalls, valid_attempt_id,
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;

// 仅保留显式标记的受控尝试。满后不再分配，也不淘汰冲突记录让同一 ID 再次生效。
const MAX_ATTEMPTS: usize = 64;
const MAX_PENDING_READS: usize = 64;
const MAX_PENDING_ID_BYTES: usize = 256 * 1024;
const CREATE: &str = "thread/start:codey:";
const FIRST: &str = "turn/start:codey:";

struct Observer {
    endpoint: String,
    sequence: u64,
    attempts: HashMap<String, Attempt>,
}

struct PendingRead {
    issued: u64,
    with_turns: bool,
}

#[derive(Default)]
struct Attempt {
    thread: Option<String>,
    calls: ObservedCalls,
    turn: Option<String>,
    dispatch: Option<u64>,
    started: Option<ExecutionContext>,
    execution: Option<u64>,
    pending_reads: HashMap<Value, PendingRead>,
    pending_id_bytes: usize,
    // 按请求发出顺序确定可发布的快照，不让迟到的 active 回包越过更新的读取或失败。
    view_floor: u64,
    view: Option<DesktopView>,
    conflict: bool,
    ended: bool,
}

fn id(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

// 标识由本机中继绑定，原生消息未携带时不要求回显，但不能无视显式冲突。
fn wrong_target(value: &Value, key: &str, endpoint: &str) -> bool {
    value.get("attemptId").is_some_and(|v| v != key)
        || value.get("endpoint").is_some_and(|v| v != endpoint)
}

impl Observer {
    fn new() -> Self {
        Self {
            endpoint: crate::uuid::Uuid::new_v4().to_string(),
            sequence: 0,
            attempts: HashMap::new(),
        }
    }

    fn observe_line(&mut self, line: &[u8], input: bool) {
        if self.attempts.is_empty() && (!input || memchr::memmem::find(line, b":codey:").is_none())
        {
            return;
        }
        match serde_json::from_slice(line) {
            Ok(msg) if input => self.request(&msg),
            Ok(msg) => self.output(&msg),
            Err(_) => self.observation_gap(),
        }
    }

    fn request(&mut self, msg: &Value) {
        let rpc = msg["id"].as_str().unwrap_or_default();
        let method = msg["method"].as_str();
        let thread = id(&msg["params"]["threadId"]);
        let create = rpc.strip_prefix(CREATE).filter(|s| valid_attempt_id(s));
        let marked = rpc.strip_prefix(FIRST).filter(|s| valid_attempt_id(s));
        if let Some(key) = create.or(marked)
            && (self.attempts.len() < MAX_ATTEMPTS || self.attempts.contains_key(key))
        {
            let a = self.attempts.entry(key.into()).or_default();
            a.conflict |= wrong_target(&msg["params"], key, &self.endpoint);
            // 记录的是输入请求，不是成功应答。冲突后继续计数，不能把重复发送折成一次。
            match method {
                Some("thread/start") => {
                    a.calls.thread_start += 1;
                    a.conflict |= create.is_none() || a.calls.thread_start != 1;
                }
                Some("turn/start") => {
                    a.calls.turn_start += 1;
                    a.conflict |= marked.is_none()
                        || a.calls.turn_start != 1
                        || thread.is_none()
                        || thread != a.thread.as_deref();
                }
                _ => a.conflict = true,
            }
        }
        for (key, a) in &mut self.attempts {
            if thread.is_none() || a.thread.as_deref() != thread || a.conflict || a.ended {
                continue;
            }
            match method {
                Some("turn/start") if marked != Some(key.as_str()) => a.conflict = true,
                Some("thread/read") if msg["id"].is_string() || msg["id"].is_number() => {
                    if rpc.starts_with(CREATE) || rpc.starts_with(FIRST) {
                        a.conflict = true;
                        a.observation_gap();
                        continue;
                    }
                    // 同一请求 ID 有两个在途读取，已无法证明下一条回执的时序。
                    // 必须在配额检查之前检测重复 ID，避免超限时掩盖冲突标记。
                    if a.pending_reads.contains_key(&msg["id"]) {
                        a.conflict = true;
                        a.observation_gap();
                        continue;
                    }
                    // 回执可能丢失。超限后无法安全淘汰旧 ID，否则迟到的回执可能匹配新请求。
                    if a.pending_reads.len() >= MAX_PENDING_READS
                        || a.pending_id_bytes.saturating_add(rpc.len()) > MAX_PENDING_ID_BYTES
                    {
                        a.observation_gap();
                        continue;
                    }
                    self.sequence += 1;
                    let read = PendingRead {
                        issued: self.sequence,
                        with_turns: msg["params"]["includeTurns"] == true,
                    };
                    if read.with_turns {
                        a.invalidate_view(read.issued);
                    }
                    a.pending_reads.insert(msg["id"].clone(), read);
                    a.pending_id_bytes = a.pending_id_bytes.saturating_add(rpc.len());
                }
                Some("thread/archive" | "thread/unsubscribe" | "thread/resume") => a.ended = true,
                _ => {}
            }
        }
    }

    fn output(&mut self, msg: &Value) {
        self.sequence += 1;
        let seq = self.sequence;
        if let Some(method) = msg["method"].as_str() {
            let p = &msg["params"];
            let Some(thread) = id(&p["threadId"]) else {
                return;
            };
            if msg.get("id").is_none() {
                for (key, a) in &mut self.attempts {
                    if a.thread.as_deref() != Some(thread) {
                        a.conflict |= p["attemptId"] == *key || p["turn"]["attemptId"] == *key;
                    } else if !a.ended {
                        if wrong_target(p, key, &self.endpoint)
                            || wrong_target(&p["turn"], key, &self.endpoint)
                            || p["turn"]
                                .get("threadId")
                                .is_some_and(|v| id(v) != Some(thread))
                        {
                            a.conflict = true;
                        }
                        a.event(method, p, seq);
                    }
                }
            }
            return;
        }
        let rpc = msg["id"].as_str().unwrap_or_default();
        let result = &msg["result"];
        if let Some(key) = rpc.strip_prefix(CREATE) {
            let thread = id(&result["thread"]["id"]);
            let mut reused = false;
            for (other, a) in &mut self.attempts {
                if other != key && thread.is_some() && a.thread.as_deref() == thread {
                    a.conflict = true;
                    reused = true;
                }
            }
            if let Some(a) = self.attempts.get_mut(key) {
                a.conflict |= reused
                    || wrong_target(result, key, &self.endpoint)
                    || wrong_target(&result["thread"], key, &self.endpoint)
                    || thread.is_none()
                    || msg.get("error").is_some()
                    || a.thread.is_some() && a.thread.as_deref() != thread;
                if !a.conflict {
                    a.thread = thread.map(str::to_owned);
                }
            }
        } else if let Some(key) = rpc.strip_prefix(FIRST) {
            if let Some(a) = self.attempts.get_mut(key) {
                let turn = &result["turn"];
                a.conflict |= a.calls.turn_start != 1
                    || msg.get("error").is_some()
                    || wrong_target(result, key, &self.endpoint)
                    || wrong_target(turn, key, &self.endpoint)
                    || turn.get("status").is_some_and(|v| v != "inProgress")
                    || result
                        .get("threadId")
                        .is_some_and(|t| id(t) != a.thread.as_deref())
                    || turn
                        .get("threadId")
                        .is_some_and(|t| id(t) != a.thread.as_deref());
                if a.bind_turn(&turn["id"]) {
                    a.dispatch.get_or_insert(seq);
                }
            }
        } else {
            for (key, a) in &mut self.attempts {
                let Some(read) = a.pending_reads.remove(&msg["id"]) else {
                    continue;
                };
                a.pending_id_bytes -= rpc.len();
                if a.dispatch.is_none_or(|dispatch| read.issued <= dispatch) {
                    continue;
                }
                if msg.get("error").is_some() {
                    a.invalidate_view(read.issued);
                    continue;
                }
                let thread = &result["thread"];
                a.conflict |= wrong_target(result, key, &self.endpoint)
                    || wrong_target(thread, key, &self.endpoint)
                    || id(&thread["id"]) != a.thread.as_deref();
                // 桌面也会只读取状态。明确结束足以撤销旧快照，active 却不能证明首轮在执行。
                let status = &thread["status"];
                match thread_status(status) {
                    Some(state) if state != "active" => a.ended = true,
                    _ if read.with_turns => {
                        a.snapshot(key, &self.endpoint, read.issued, seq, thread);
                    }
                    None => a.invalidate_view(read.issued),
                    Some(_) => {}
                }
            }
        }
    }

    fn observation_gap(&mut self) {
        // 无法判断跳过的行是否为结束或冲突事件。冻结已有尝试，不影响以后的新 ID。
        for a in self.attempts.values_mut() {
            a.observation_gap();
        }
    }

    fn read(&self, key: &str) -> DesktopEvidence {
        let mut evidence = DesktopEvidence {
            endpoint: Some(self.endpoint.clone()),
            ..DesktopEvidence::default()
        };
        let Some(a) = self.attempts.get(key) else {
            return evidence;
        };
        evidence.observed_calls = Some(a.calls);
        evidence.conflict = a.conflict;
        let (Some(thread), Some(turn), Some(sequence)) = (&a.thread, &a.turn, a.dispatch) else {
            return evidence;
        };
        if a.conflict {
            return evidence;
        }
        let binding = Dispatch {
            endpoint: self.endpoint.clone(),
            attempt_id: key.into(),
            thread_id: thread.clone(),
            turn_id: turn.clone(),
            sequence,
        };
        if let (Some(context), Some(sequence)) = (&a.started, a.execution) {
            evidence.local_start = Some(LocalStart {
                binding: Dispatch {
                    sequence,
                    ..binding.clone()
                },
                context: context.clone(),
            });
        }
        evidence.dispatch = Some(binding);
        if !a.ended {
            evidence.view = a.view.clone();
        }
        evidence
    }
}

impl Attempt {
    fn observation_gap(&mut self) {
        self.ended = true;
        self.pending_reads.clear();
        self.pending_id_bytes = 0;
        self.view = None;
    }

    fn bind_turn(&mut self, value: &Value) -> bool {
        let Some(turn) = id(value) else {
            self.conflict = true;
            return false;
        };
        self.conflict |= self.turn.get_or_insert_with(|| turn.into()) != turn;
        !self.conflict
    }

    fn event(&mut self, method: &str, p: &Value, seq: u64) {
        if self.conflict || self.ended {
            return;
        }
        match method {
            "turn/started" => {
                let turn = &p["turn"];
                if self.calls.turn_start != 1
                    || !self.bind_turn(&turn["id"])
                    || turn["status"] != "inProgress"
                {
                    self.conflict = true;
                    return;
                }
                // 普通 started 通知的字段可能不全；不从请求、历史或之后的快照补造。
                let Ok(ctx) = ExecutionContext::deserialize(turn) else {
                    // 缺字段不能补齐前一次通知，也不能沿用之前的执行证据。
                    self.ended |= self.started.is_some();
                    self.execution = None;
                    return;
                };
                let Some(ctx) = ctx.normalize_local() else {
                    self.conflict = true;
                    return;
                };
                self.conflict |= self.started.as_ref().is_some_and(|old| old != &ctx)
                    || self
                        .view
                        .as_ref()
                        .is_some_and(|view| view.thread.context != ctx);
                self.started = Some(ctx);
            }
            "item/started"
                if matches!(
                    p["item"]["type"].as_str(),
                    Some("agentMessage" | "reasoning" | "commandExecution" | "mcpToolCall")
                ) =>
            {
                if self.calls.turn_start != 1 {
                    self.conflict = true;
                } else if self.bind_turn(&p["turnId"]) && self.started.is_some() {
                    self.execution.get_or_insert(seq);
                }
            }
            "turn/completed" | "thread/closed" => self.ended = true,
            "thread/status/changed"
                if self.calls.turn_start == 1 && thread_status(&p["status"]) != Some("active") =>
            {
                self.ended = true
            }
            _ => {}
        }
    }

    fn invalidate_view(&mut self, issued: u64) {
        if issued >= self.view_floor {
            self.view_floor = issued;
            self.view = None;
        }
    }

    fn snapshot(&mut self, key: &str, endpoint: &str, issued: u64, seq: u64, value: &Value) {
        if self.ended || self.conflict || self.dispatch.is_none_or(|s| seq <= s) {
            return;
        }
        let Some(turns) = value["turns"].as_array() else {
            return;
        };
        let [first] = turns.as_slice() else {
            self.conflict |= turns.len() > 1;
            return;
        };
        if id(&first["id"]) != self.turn.as_deref()
            || wrong_target(first, key, endpoint)
            || first
                .get("threadId")
                .is_some_and(|v| id(v) != self.thread.as_deref())
        {
            self.conflict = true;
            return;
        }
        // 终态不依赖完整工作区配置；不能让较早发出的读取在迟到时恢复已结束的首轮。
        if first["status"] != "inProgress" {
            self.ended = true;
            return;
        }
        let normalized_thread;
        let thread_value = if let Some(state) = value["status"].as_str() {
            let mut cloned = value.clone();
            cloned["status"] = serde_json::json!({ "type": state });
            normalized_thread = cloned;
            &normalized_thread
        } else {
            value
        };
        let Ok(mut thread) = DesktopThread::deserialize(thread_value) else {
            return;
        };
        let Some(context) = thread.context.normalize_local() else {
            self.conflict = true;
            return;
        };
        thread.context = context;
        if self
            .started
            .as_ref()
            .is_some_and(|ctx| ctx != &thread.context)
        {
            self.conflict = true;
            return;
        }
        // 旧读取仍能证明终态或身份冲突，但不能发布快照或刷新它的序号。
        if issued != self.view_floor {
            return;
        }
        let Some(turn_id) = self.turn.clone() else {
            return;
        };
        self.view = Some(DesktopView {
            endpoint: endpoint.into(),
            sequence: seq,
            thread,
            first_turn: FirstTurn {
                id: turn_id,
                attempt_id: key.into(),
                status: "inProgress".into(),
            },
        });
    }
}

fn thread_status(value: &Value) -> Option<&str> {
    value.as_str().or_else(|| value["type"].as_str())
}
