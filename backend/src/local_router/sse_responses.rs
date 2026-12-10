use super::*;

#[derive(Clone, Copy, Debug)]
pub(crate) enum StreamOutputKind {
    Reasoning(usize),
    Message(usize),
    Tool(usize),
}

#[derive(Debug)]
pub(crate) struct ResponsesStreamReasoning {
    item_id: String,
    output_index: usize,
    text: String,
    completed: bool,
}

#[derive(Debug)]
pub(crate) struct ResponsesStreamMessage {
    pub(crate) item_id: String,
    pub(crate) output_index: usize,
    pub(crate) text: String,
    pub(crate) refusal: String,
    pub(crate) annotations: Vec<Value>,
    pub(crate) text_content_index: Option<usize>,
    pub(crate) refusal_content_index: Option<usize>,
    pub(crate) next_content_index: usize,
    pub(crate) completed: bool,
}

#[derive(Debug)]
pub(crate) struct ResponsesStreamTool {
    pub(crate) item_id: String,
    /// 在真正向下游发出 `response.output_item.added` 时才分配：被丢弃或合并掉的槽位
    /// 不应该占用编号，否则下游会看到从中间开始的 `output_index`。
    pub(crate) output_index: Option<usize>,
    pub(crate) call_id: String,
    pub(crate) name: String,
    pub(crate) response_name: Option<ResponsesToolName>,
    pub(crate) arguments: String,
    pub(crate) response_input: Option<String>,
    pub(crate) emitted_arguments: usize,
    pub(crate) fallback_arguments: Option<String>,
    pub(crate) added: bool,
}

#[derive(Debug)]
pub(crate) struct ResponsesSseState<'a> {
    pub(crate) response_id: String,
    pub(crate) model: String,
    pub(crate) tool_bridge: &'a ResponsesToolBridge,
    pub(crate) created_at: i64,
    pub(crate) next_output_index: usize,
    pub(crate) messages: Vec<ResponsesStreamMessage>,
    pub(crate) reasonings: Vec<ResponsesStreamReasoning>,
    pub(crate) tools: BTreeMap<usize, ResponsesStreamTool>,
    pub(crate) output_order: Vec<StreamOutputKind>,
    pub(crate) terminal_started: bool,
}

impl<'a> ResponsesSseState<'a> {
    pub(crate) fn new(model: &str, tool_bridge: &'a ResponsesToolBridge) -> Self {
        Self {
            response_id: format!("resp_codey_{}", Uuid::new_v4()),
            model: model.to_string(),
            tool_bridge,
            created_at: current_unix_timestamp(),
            next_output_index: 0,
            messages: Vec::new(),
            reasonings: Vec::new(),
            tools: BTreeMap::new(),
            output_order: Vec::new(),
            terminal_started: false,
        }
    }

    pub(crate) fn active_message(&self) -> Option<&ResponsesStreamMessage> {
        match self.output_order.last() {
            Some(&StreamOutputKind::Message(index)) => self
                .messages
                .get(index)
                .filter(|message| !message.completed),
            _ => None,
        }
    }

    pub(crate) fn active_message_mut(&mut self) -> Option<&mut ResponsesStreamMessage> {
        match self.output_order.last() {
            Some(&StreamOutputKind::Message(index)) => self
                .messages
                .get_mut(index)
                .filter(|message| !message.completed),
            _ => None,
        }
    }

    pub(crate) async fn start<D>(&self, downstream: &mut D) -> Result<()>
    where
        D: ResponsesDownstream + ?Sized,
    {
        downstream.start_event_stream().await?;
        downstream
            .write_event(&json!({
                "type":"response.created",
                "response":{
                    "id":self.response_id,
                    "object":"response",
                    "created_at":self.created_at,
                    "status":"in_progress",
                    "model":self.model,
                    "output":[],
                    "error":Value::Null,
                    "incomplete_details":Value::Null,
                }
            }))
            .await
    }

    fn finalize_open_non_tool_items(&mut self, events: &mut Vec<Value>) {
        for &kind in &self.output_order {
            match kind {
                StreamOutputKind::Reasoning(index) => {
                    if let Some(reasoning) = self.reasonings.get_mut(index)
                        && !reasoning.completed
                    {
                        events.push(json!({
                            "type":"response.output_item.done",
                            "response_id":self.response_id,
                            "output_index":reasoning.output_index,
                            "item":chat_reasoning_item(&reasoning.item_id, &reasoning.text, "completed"),
                        }));
                        reasoning.completed = true;
                    }
                }
                StreamOutputKind::Message(index) => {
                    if let Some(message) = self.messages.get_mut(index)
                        && !message.completed
                    {
                        events.extend(stream_message_done_events(&self.response_id, message));
                        message.completed = true;
                    }
                }
                StreamOutputKind::Tool(_) => {}
            }
        }
    }

    fn merge_split_chat_tool_slots(&mut self) {
        if let Some((target, source)) =
            chat_tool_merge_pair(&self.tools, |tool| tool.name.is_empty())
            && let Some(merged) = self.tools.remove(&source)
        {
            let tool = self.tools.get_mut(&target).expect("named tool exists");
            if tool.call_id.is_empty() {
                tool.call_id = merged.call_id;
            }
            if tool.arguments.is_empty() {
                tool.arguments = merged.arguments;
            } else {
                tool.arguments.push_str(&merged.arguments);
            }
        }
    }

    fn flush_pending_named_tool_at(
        &mut self,
        upstream_index: usize,
        events: &mut Vec<Value>,
    ) -> Result<()> {
        let Some(response_name) = ({
            let Some(tool) = self.tools.get(&upstream_index) else {
                return Ok(());
            };
            if tool.added || tool.name.is_empty() {
                return Ok(());
            }
            self.tool_bridge
                .restore_stream_upstream_name(&tool.name, true)?
        }) else {
            return Ok(());
        };
        self.finalize_open_non_tool_items(events);
        let output_index = self.next_output_index;
        self.next_output_index += 1;
        let response_id = self.response_id.clone();
        let tool = self
            .tools
            .get_mut(&upstream_index)
            .expect("tool entry exists");
        if tool.call_id.is_empty() {
            tool.call_id = format!("call_codey_{}", Uuid::new_v4());
        }
        if tool.item_id.is_empty() {
            tool.item_id = responses_tool_call_item_id(&response_name);
        }
        tool.output_index = Some(output_index);
        tool.added = true;
        self.output_order
            .push(StreamOutputKind::Tool(upstream_index));
        events.push(json!({
            "type":"response.output_item.added",
            "response_id":response_id,
            "output_index":output_index,
            "item":responses_tool_call_item_with_id(
                &response_name,
                tool.item_id.clone(),
                tool.call_id.clone(),
                responses_tool_call_initial_payload(&response_name),
                "in_progress",
            )
        }));
        if response_name.is_function() && tool.emitted_arguments < tool.arguments.len() {
            let delta = &tool.arguments[tool.emitted_arguments..];
            events.push(json!({
                "type":"response.function_call_arguments.delta",
                "response_id":response_id,
                "item_id":tool.item_id,
                "output_index":output_index,
                "delta":delta,
            }));
            tool.emitted_arguments = tool.arguments.len();
        }
        tool.response_name = Some(response_name);
        Ok(())
    }

    pub(crate) fn flush_pending_named_tools(&mut self) -> Result<Vec<Value>> {
        self.merge_split_chat_tool_slots();
        let pending: Vec<usize> = self
            .tools
            .iter()
            .filter(|(_, tool)| !tool.added && !tool.name.is_empty())
            .map(|(index, _)| *index)
            .collect();
        let mut events = Vec::new();
        for upstream_index in pending {
            self.flush_pending_named_tool_at(upstream_index, &mut events)?;
        }
        Ok(events)
    }

    pub(crate) async fn finish_tool_block<D>(
        &mut self,
        downstream: &mut D,
        upstream_index: usize,
    ) -> Result<()>
    where
        D: ResponsesDownstream + ?Sized,
    {
        let mut events = Vec::new();
        self.flush_pending_named_tool_at(upstream_index, &mut events)?;
        self.write_events(downstream, events).await
    }

    pub(crate) fn reasoning_delta(&mut self, delta: &str) -> Result<Vec<Value>> {
        let mut events = if !delta.is_empty() {
            self.flush_pending_named_tools()?
        } else {
            Vec::new()
        };
        let active_reasoning = matches!(
            self.output_order.last(),
            Some(&StreamOutputKind::Reasoning(index))
                if index + 1 == self.reasonings.len() && !self.reasonings[index].completed
        );
        if !active_reasoning {
            self.finalize_open_non_tool_items(&mut events);
            let output_index = self.next_output_index;
            self.next_output_index += 1;
            let reasoning_index = self.reasonings.len();
            let item_id = format!("rs_codey_{}", Uuid::new_v4());
            events.push(json!({
                "type":"response.output_item.added", "response_id":self.response_id,
                "output_index":output_index,
                "item":chat_reasoning_item(&item_id, "", "in_progress"),
            }));
            self.reasonings.push(ResponsesStreamReasoning {
                item_id,
                output_index,
                text: String::new(),
                completed: false,
            });
            self.output_order
                .push(StreamOutputKind::Reasoning(reasoning_index));
        }
        let active = self.reasonings.last_mut().expect("reasoning exists");
        active.text.push_str(delta);
        if !delta.is_empty() {
            events.push(json!({
                "type": "response.reasoning_summary_text.delta",
                "response_id": self.response_id,
                "item_id": active.item_id,
                "output_index": active.output_index,
                "summary_index": 0,
                "delta": delta,
            }));
        }
        Ok(events)
    }

    pub(crate) fn ensure_message(&mut self) -> Result<Vec<Value>> {
        let mut events = self.flush_pending_named_tools()?;
        if self.active_message().is_some() {
            return Ok(events);
        }
        self.finalize_open_non_tool_items(&mut events);
        let output_index = self.next_output_index;
        self.next_output_index += 1;
        let message_index = self.messages.len();
        let item_id = format!("msg_codey_{}", Uuid::new_v4());
        self.messages.push(ResponsesStreamMessage {
            item_id: item_id.clone(),
            output_index,
            text: String::new(),
            refusal: String::new(),
            annotations: Vec::new(),
            text_content_index: None,
            refusal_content_index: None,
            next_content_index: 0,
            completed: false,
        });
        self.output_order
            .push(StreamOutputKind::Message(message_index));
        events.push(json!({
            "type":"response.output_item.added",
            "response_id":self.response_id,
            "output_index":output_index,
            "item":{
                "id":item_id,
                "type":"message",
                "status":"in_progress",
                "role":"assistant",
                "content":[],
            }
        }));
        Ok(events)
    }

    pub(crate) async fn emit_text_delta<D>(&mut self, downstream: &mut D, delta: &str) -> Result<()>
    where
        D: ResponsesDownstream + ?Sized,
    {
        if delta.is_empty() {
            return Ok(());
        }
        let added_message = self.ensure_message()?;
        for event in added_message {
            downstream.write_event(&event).await?;
        }
        let (item_id, output_index, content_index, needs_part_added) = {
            let message = self
                .active_message_mut()
                .expect("message state must exist after ensure_message");
            let content_index = *message.text_content_index.get_or_insert_with(|| {
                let index = message.next_content_index;
                message.next_content_index += 1;
                index
            });
            let needs_part_added = message.text.is_empty();
            message.text.push_str(delta);
            (
                message.item_id.clone(),
                message.output_index,
                content_index,
                needs_part_added,
            )
        };
        if needs_part_added {
            downstream
                .write_event(&json!({
                    "type":"response.content_part.added",
                    "response_id":self.response_id,
                    "item_id":item_id,
                    "output_index":output_index,
                    "content_index":content_index,
                    "part":{"type":"output_text","text":"","annotations":[]},
                }))
                .await?;
        }
        downstream
            .write_borrowed_delta(
                "response.output_text.delta",
                &self.response_id,
                &item_id,
                output_index,
                Some(content_index),
                delta,
            )
            .await
    }

    pub(crate) async fn emit_refusal_delta<D>(
        &mut self,
        downstream: &mut D,
        delta: &str,
    ) -> Result<()>
    where
        D: ResponsesDownstream + ?Sized,
    {
        if delta.is_empty() {
            return Ok(());
        }
        let added_message = self.ensure_message()?;
        for event in added_message {
            downstream.write_event(&event).await?;
        }
        let (item_id, output_index, content_index, needs_part_added) = {
            let message = self
                .active_message_mut()
                .expect("message state must exist after ensure_message");
            let content_index = *message.refusal_content_index.get_or_insert_with(|| {
                let index = message.next_content_index;
                message.next_content_index += 1;
                index
            });
            let needs_part_added = message.refusal.is_empty();
            message.refusal.push_str(delta);
            (
                message.item_id.clone(),
                message.output_index,
                content_index,
                needs_part_added,
            )
        };
        if needs_part_added {
            downstream
                .write_event(&json!({
                    "type":"response.content_part.added",
                    "response_id":self.response_id,
                    "item_id":item_id,
                    "output_index":output_index,
                    "content_index":content_index,
                    "part":{"type":"refusal","refusal":""},
                }))
                .await?;
        }
        downstream
            .write_borrowed_delta(
                "response.refusal.delta",
                &self.response_id,
                &item_id,
                output_index,
                Some(content_index),
                delta,
            )
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn emit_tool_delta<D>(
        &mut self,
        downstream: &mut D,
        upstream_index: usize,
        call_id: Option<&str>,
        name_delta: Option<&str>,
        arguments_delta: Option<&str>,
        fallback_arguments: Option<String>,
        final_name: bool,
    ) -> Result<()>
    where
        D: ResponsesDownstream + ?Sized,
    {
        let should_add = {
            let tool = self
                .tools
                .entry(upstream_index)
                .or_insert_with(|| ResponsesStreamTool {
                    item_id: String::new(),
                    output_index: None,
                    call_id: String::new(),
                    name: String::new(),
                    response_name: None,
                    arguments: String::new(),
                    response_input: None,
                    emitted_arguments: 0,
                    fallback_arguments: None,
                    added: false,
                });
            if tool.call_id.is_empty()
                && let Some(call_id) = call_id.filter(|value| !value.is_empty())
            {
                tool.call_id = call_id.to_string();
            }
            if let Some(name_delta) = name_delta {
                tool.name.push_str(name_delta);
            }
            if tool.fallback_arguments.is_none() {
                tool.fallback_arguments = fallback_arguments;
            }
            if let Some(arguments_delta) = arguments_delta {
                tool.arguments.push_str(arguments_delta);
            }
            if tool.response_name.is_none()
                && !tool.name.is_empty()
                && let Some(response_name) = self
                    .tool_bridge
                    .restore_stream_upstream_name(&tool.name, final_name)?
            {
                tool.response_name = Some(response_name);
            }
            !tool.added && tool.response_name.is_some()
        };

        if should_add {
            let output_index = self.next_output_index;
            self.next_output_index += 1;
            let tool = self
                .tools
                .get_mut(&upstream_index)
                .expect("tool entry exists");
            let response_name = tool
                .response_name
                .as_ref()
                .expect("response_name checked above");
            if tool.call_id.is_empty() {
                tool.call_id = format!("call_codey_{}", Uuid::new_v4());
            }
            if tool.item_id.is_empty() {
                tool.item_id = responses_tool_call_item_id(response_name);
            }
            tool.output_index = Some(output_index);
            tool.added = true;
            let added_event = json!({
                "type":"response.output_item.added",
                "response_id":self.response_id,
                "output_index":output_index,
                "item":responses_tool_call_item_with_id(
                    response_name,
                    tool.item_id.clone(),
                    tool.call_id.clone(),
                    responses_tool_call_initial_payload(response_name),
                    "in_progress",
                )
            });
            self.output_order
                .push(StreamOutputKind::Tool(upstream_index));
            downstream.write_event(&added_event).await?;
        }
        let tool = self
            .tools
            .get_mut(&upstream_index)
            .expect("tool entry exists");
        if tool.added
            && tool
                .response_name
                .as_ref()
                .is_some_and(ResponsesToolName::is_function)
            && tool.emitted_arguments < tool.arguments.len()
        {
            let start = tool.emitted_arguments;
            tool.emitted_arguments = tool.arguments.len();
            let output_index = tool.output_index.expect("added tool owns an output index");
            let tool = self.tools.get(&upstream_index).expect("tool entry exists");
            downstream
                .write_borrowed_delta(
                    "response.function_call_arguments.delta",
                    &self.response_id,
                    &tool.item_id,
                    output_index,
                    None,
                    &tool.arguments[start..],
                )
                .await?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn tool_delta(
        &mut self,
        upstream_index: usize,
        call_id: Option<&str>,
        name_delta: Option<&str>,
        arguments_delta: Option<&str>,
        fallback_arguments: Option<String>,
    ) -> Result<Vec<Value>> {
        let response_id = self.response_id.clone();
        let should_add = {
            let tool = self
                .tools
                .entry(upstream_index)
                .or_insert_with(|| ResponsesStreamTool {
                    item_id: String::new(),
                    output_index: None,
                    call_id: String::new(),
                    name: String::new(),
                    response_name: None,
                    arguments: String::new(),
                    response_input: None,
                    emitted_arguments: 0,
                    fallback_arguments: None,
                    added: false,
                });
            if tool.call_id.is_empty()
                && let Some(call_id) = call_id.filter(|value| !value.is_empty())
            {
                tool.call_id = call_id.to_string();
            }
            if let Some(name_delta) = name_delta {
                tool.name.push_str(name_delta);
            }
            if tool.fallback_arguments.is_none() {
                tool.fallback_arguments = fallback_arguments;
            }
            if let Some(arguments_delta) = arguments_delta {
                tool.arguments.push_str(arguments_delta);
            }
            if tool.response_name.is_none()
                && !tool.name.is_empty()
                && let Some(response_name) = self
                    .tool_bridge
                    .restore_stream_upstream_name(&tool.name, false)?
            {
                tool.response_name = Some(response_name);
            }
            !tool.added && tool.response_name.is_some()
        };

        let mut events = Vec::new();
        if should_add {
            let output_index = self.next_output_index;
            self.next_output_index += 1;
            let tool = self
                .tools
                .get_mut(&upstream_index)
                .expect("tool entry exists");
            let response_name = tool
                .response_name
                .as_ref()
                .expect("response_name checked above");
            if tool.call_id.is_empty() {
                tool.call_id = format!("call_codey_{}", Uuid::new_v4());
            }
            if tool.item_id.is_empty() {
                tool.item_id = responses_tool_call_item_id(response_name);
            }
            tool.output_index = Some(output_index);
            tool.added = true;
            let added_event = json!({
                "type":"response.output_item.added",
                "response_id":response_id,
                "output_index":output_index,
                "item":responses_tool_call_item_with_id(
                    response_name,
                    tool.item_id.clone(),
                    tool.call_id.clone(),
                    responses_tool_call_initial_payload(response_name),
                    "in_progress",
                )
            });
            self.output_order
                .push(StreamOutputKind::Tool(upstream_index));
            events.push(added_event);
        }
        let tool = self
            .tools
            .get_mut(&upstream_index)
            .expect("tool entry exists");
        if tool.added
            && tool
                .response_name
                .as_ref()
                .is_some_and(ResponsesToolName::is_function)
            && tool.emitted_arguments < tool.arguments.len()
        {
            let delta = &tool.arguments[tool.emitted_arguments..];
            events.push(json!({
                "type":"response.function_call_arguments.delta",
                "response_id":response_id,
                "item_id":tool.item_id,
                "output_index":tool.output_index.expect("added tool owns an output index"),
                "delta":delta,
            }));
            tool.emitted_arguments = tool.arguments.len();
        }
        Ok(events)
    }

    pub(crate) async fn write_events<D>(&self, downstream: &mut D, events: Vec<Value>) -> Result<()>
    where
        D: ResponsesDownstream + ?Sized,
    {
        for event in events {
            downstream.write_event(&event).await?;
        }
        Ok(())
    }

    pub(crate) async fn finish<D>(
        &mut self,
        downstream: &mut D,
        usage: Option<Value>,
        incomplete_reason: Option<&str>,
    ) -> Result<()>
    where
        D: ResponsesDownstream + ?Sized,
    {
        if self.terminal_started {
            return Ok(());
        }
        // 上游可能先发一个空的 tool_calls 槽位（例如 `tool_calls:[{}]`）再把内容补写
        // 到别的槽位，这里会剩下既无名字、也无参数和调用 ID 的空槽位。它没有任何可
        // 序列化的内容，直接丢弃，避免让整条流在收尾阶段失败。
        let ghosts = self
            .tools
            .iter()
            .filter(|(_, tool)| {
                tool.name.is_empty() && tool.arguments.is_empty() && tool.call_id.is_empty()
            })
            .map(|(index, _)| *index)
            .collect::<Vec<_>>();
        for index in &ghosts {
            self.tools.remove(index);
        }
        if !ghosts.is_empty() {
            self.output_order.retain(
                |kind| !matches!(kind, StreamOutputKind::Tool(index) if ghosts.contains(index)),
            );
        }
        // 上游把同一次调用拆成两种形状时（索引式增量给出 id 和参数、legacy 增量补名字，
        // 或相反），把缺名字的槽位并入唯一已命名的另一种形状。缺名字的槽位还没有向下游
        // 发出任何事件，因此这一步不会与已下发的事件冲突。
        self.merge_split_chat_tool_slots();
        for (&upstream_index, tool) in &mut self.tools {
            if tool.arguments.is_empty()
                && let Some(fallback) = tool.fallback_arguments.take()
            {
                tool.arguments = fallback;
            }
            if tool.name.is_empty() {
                anyhow::bail!("流式 function_call 缺少 name");
            }
            // 名称可能在已发出后继续收到后缀，收尾时仍须校验完整名称。
            let response_name = self
                .tool_bridge
                .restore_stream_upstream_name(&tool.name, true)?;
            if tool.response_name.is_none() {
                tool.response_name = response_name;
            }
            if tool.call_id.is_empty() {
                tool.call_id = format!("call_codey_{}", Uuid::new_v4());
            }
            let response_name = tool
                .response_name
                .as_ref()
                .expect("response tool name must be restored before serialization");
            if response_name.is_custom() && tool.response_input.is_none() {
                tool.response_input = Some(custom_tool_input_from_arguments(
                    &tool.arguments,
                    "流式 custom function arguments",
                )?);
            }
            if tool.item_id.is_empty() {
                tool.item_id = responses_tool_call_item_id(response_name);
            }
            if !tool.added {
                let output_index = self.next_output_index;
                self.next_output_index += 1;
                tool.output_index = Some(output_index);
                self.output_order
                    .push(StreamOutputKind::Tool(upstream_index));
            }
        }

        let mut events = Vec::new();
        for &kind in &self.output_order {
            match kind {
                StreamOutputKind::Reasoning(index) => {
                    if let Some(reasoning) = self.reasonings.get_mut(index)
                        && !reasoning.completed
                    {
                        events.push(json!({
                            "type":"response.output_item.done",
                            "response_id":self.response_id,
                            "output_index":reasoning.output_index,
                            "item":chat_reasoning_item(&reasoning.item_id, &reasoning.text, "completed"),
                        }));
                        reasoning.completed = true;
                    }
                }
                StreamOutputKind::Message(index) => {
                    if let Some(message) = self.messages.get_mut(index)
                        && !message.completed
                    {
                        events.extend(stream_message_done_events(&self.response_id, message));
                        message.completed = true;
                    }
                }
                StreamOutputKind::Tool(upstream_index) => {
                    let Some(tool) = self.tools.get_mut(&upstream_index) else {
                        continue;
                    };
                    let response_name = tool
                        .response_name
                        .as_ref()
                        .expect("response tool name must be restored before serialization");
                    let output_index = tool.output_index.expect("tool owns an output index");
                    if !tool.added {
                        tool.added = true;
                        events.push(json!({
                            "type":"response.output_item.added",
                            "response_id":self.response_id,
                            "output_index":output_index,
                            "item":responses_tool_call_item_with_id(
                                response_name,
                                tool.item_id.clone(),
                                tool.call_id.clone(),
                                responses_tool_call_initial_payload(response_name),
                                "in_progress",
                            )
                        }));
                    }
                    if response_name.is_custom() {
                        let input = tool.response_input.as_deref().unwrap_or_default();
                        if !input.is_empty() {
                            events.push(json!({
                                "type":"response.custom_tool_call_input.delta",
                                "response_id":self.response_id,
                                "item_id":tool.item_id,
                                "output_index":output_index,
                                "delta":input,
                            }));
                        }
                        events.push(json!({
                            "type":"response.custom_tool_call_input.done",
                            "response_id":self.response_id,
                            "item_id":tool.item_id,
                            "output_index":output_index,
                            "input":input,
                        }));
                    } else if response_name.is_function() {
                        if tool.emitted_arguments < tool.arguments.len() {
                            let delta = &tool.arguments[tool.emitted_arguments..];
                            events.push(json!({
                                "type":"response.function_call_arguments.delta",
                                "response_id":self.response_id,
                                "item_id":tool.item_id,
                                "output_index":output_index,
                                "delta":delta,
                            }));
                            tool.emitted_arguments = tool.arguments.len();
                        }
                        events.push(json!({
                            "type":"response.function_call_arguments.done",
                            "response_id":self.response_id,
                            "item_id":tool.item_id,
                            "output_index":output_index,
                            "arguments":tool.arguments,
                        }));
                    }
                    events.push(json!({
                        "type":"response.output_item.done",
                        "response_id":self.response_id,
                        "output_index":output_index,
                        "item":stream_tool_item(tool)?,
                    }));
                }
            }
        }

        let output = self
            .output_order
            .iter()
            .filter_map(|kind| match kind {
                StreamOutputKind::Reasoning(index) => {
                    self.reasonings.get(*index).map(|reasoning| {
                        Ok(chat_reasoning_item(
                            &reasoning.item_id,
                            &reasoning.text,
                            "completed",
                        ))
                    })
                }
                StreamOutputKind::Message(index) => self
                    .messages
                    .get(*index)
                    .map(|message| Ok(stream_message_item(message))),
                StreamOutputKind::Tool(index) => self.tools.get(index).map(stream_tool_item),
            })
            .collect::<Result<Vec<_>>>()?;
        let output_text: String = self
            .messages
            .iter()
            .map(|message| message.text.as_str())
            .collect();
        let status = if incomplete_reason.is_some() {
            "incomplete"
        } else {
            "completed"
        };
        downstream.remember_adapted_response(&self.response_id, &output)?;
        let mut response = json!({
            "id":self.response_id,
            "object":"response",
            "created_at":self.created_at,
            "status":status,
            "model":self.model,
            "output":output,
            "output_text":output_text,
            "error":Value::Null,
            "incomplete_details":incomplete_reason.map(|reason| json!({"reason":reason})),
        });
        if let Some(usage) = usage {
            response
                .as_object_mut()
                .expect("streaming Responses wrapper must be an object")
                .insert("usage".to_string(), usage);
        }
        let terminal_type = if incomplete_reason.is_some() {
            "response.incomplete"
        } else {
            "response.completed"
        };
        self.write_events(downstream, events).await?;
        self.terminal_started = true;
        downstream
            .write_event(&json!({"type":terminal_type,"response":response}))
            .await?;
        downstream.finish_event_stream().await
    }

    #[cfg(test)]
    pub(crate) async fn fail<D>(
        &mut self,
        downstream: &mut D,
        code: &str,
        message: &str,
    ) -> Result<()>
    where
        D: ResponsesDownstream + ?Sized,
    {
        self.fail_with_error(
            downstream,
            json!({"type":"codey_route_error","code":code,"message":message}),
        )
        .await
    }

    pub(crate) async fn fail_with_error<D>(
        &mut self,
        downstream: &mut D,
        error: Value,
    ) -> Result<()>
    where
        D: ResponsesDownstream + ?Sized,
    {
        if self.terminal_started {
            return Ok(());
        }
        self.terminal_started = true;
        downstream
            .write_event(&json!({
                "type":"response.failed",
                "response":{
                    "id":self.response_id,
                    "object":"response",
                    "created_at":self.created_at,
                    "status":"failed",
                    "model":self.model,
                    "output":[],
                    "error":error,
                    "incomplete_details":Value::Null,
                }
            }))
            .await?;
        downstream.finish_event_stream().await
    }
}

pub(crate) fn stream_message_done_events(
    response_id: &str,
    message: &ResponsesStreamMessage,
) -> Vec<Value> {
    let mut events = Vec::new();
    if let Some(content_index) = message.text_content_index {
        events.push(json!({
            "type":"response.output_text.done",
            "response_id":response_id,
            "item_id":message.item_id,
            "output_index":message.output_index,
            "content_index":content_index,
            "text":message.text,
        }));
        events.push(json!({
            "type":"response.content_part.done",
            "response_id":response_id,
            "item_id":message.item_id,
            "output_index":message.output_index,
            "content_index":content_index,
            "part":{"type":"output_text","text":message.text,"annotations":message.annotations},
        }));
    }
    if let Some(content_index) = message.refusal_content_index {
        events.push(json!({
            "type":"response.refusal.done",
            "response_id":response_id,
            "item_id":message.item_id,
            "output_index":message.output_index,
            "content_index":content_index,
            "refusal":message.refusal,
        }));
        events.push(json!({
            "type":"response.content_part.done",
            "response_id":response_id,
            "item_id":message.item_id,
            "output_index":message.output_index,
            "content_index":content_index,
            "part":{"type":"refusal","refusal":message.refusal},
        }));
    }
    events.push(json!({
        "type":"response.output_item.done",
        "response_id":response_id,
        "output_index":message.output_index,
        "item":stream_message_item(message),
    }));
    events
}

pub(crate) fn stream_message_item(message: &ResponsesStreamMessage) -> Value {
    let mut content = Vec::new();
    if message.text_content_index.is_some() {
        content.push((
            message.text_content_index.unwrap_or_default(),
            json!({"type":"output_text","text":message.text,"annotations":message.annotations}),
        ));
    }
    if message.refusal_content_index.is_some() {
        content.push((
            message.refusal_content_index.unwrap_or_default(),
            json!({"type":"refusal","refusal":message.refusal}),
        ));
    }
    content.sort_by_key(|(index, _)| *index);
    json!({
        "id":message.item_id,
        "type":"message",
        "status":"completed",
        "role":"assistant",
        "content":content.into_iter().map(|(_, part)| part).collect::<Vec<_>>(),
    })
}

pub(crate) fn responses_tool_call_initial_payload(tool_name: &ResponsesToolName) -> Value {
    if tool_name.is_tool_search() {
        Value::Object(serde_json::Map::new())
    } else {
        Value::String(String::new())
    }
}

pub(crate) fn stream_tool_item(tool: &ResponsesStreamTool) -> Result<Value> {
    let response_name = tool
        .response_name
        .as_ref()
        .expect("stream tool response name must be restored before serialization");
    let payload = if response_name.is_custom() {
        Value::String(tool.response_input.clone().unwrap_or_default())
    } else if response_name.is_tool_search() {
        let arguments = serde_json::from_str::<Value>(&tool.arguments)
            .context("流式 tool_search function arguments 不是有效 JSON")?;
        if !arguments.is_object() {
            anyhow::bail!("流式 tool_search function arguments 必须是 JSON 对象");
        }
        arguments
    } else {
        Value::String(tool.arguments.clone())
    };
    Ok(responses_tool_call_item_with_id(
        response_name,
        tool.item_id.clone(),
        tool.call_id.clone(),
        payload,
        "completed",
    ))
}

#[derive(serde::Serialize)]
struct BorrowedResponsesDeltaEvent<'a> {
    #[serde(rename = "type")]
    event_type: &'static str,
    response_id: &'a str,
    item_id: &'a str,
    output_index: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    content_index: Option<usize>,
    delta: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_id: Option<&'a str>,
}

pub(crate) fn encode_responses_websocket_delta_event(
    event_type: &'static str,
    response_id: &str,
    item_id: &str,
    output_index: usize,
    content_index: Option<usize>,
    delta: &str,
    stream_id: Option<&str>,
) -> Result<String> {
    serde_json::to_string(&BorrowedResponsesDeltaEvent {
        event_type,
        response_id,
        item_id,
        output_index,
        content_index,
        delta,
        stream_id,
    })
    .context("序列化 Responses WebSocket delta 事件失败")
}

pub(crate) async fn write_responses_sse_delta_event(
    stream: &mut TcpStream,
    event_type: &'static str,
    response_id: &str,
    item_id: &str,
    output_index: usize,
    content_index: Option<usize>,
    delta: &str,
) -> Result<()> {
    let mut payload = Vec::with_capacity(160 + delta.len());
    payload.extend_from_slice(b"event: ");
    payload.extend_from_slice(event_type.as_bytes());
    payload.extend_from_slice(b"\ndata: ");
    serde_json::to_writer(
        &mut payload,
        &BorrowedResponsesDeltaEvent {
            event_type,
            response_id,
            item_id,
            output_index,
            content_index,
            delta,
            stream_id: None,
        },
    )
    .context("序列化 Responses SSE delta 事件失败")?;
    payload.extend_from_slice(b"\n\n");
    write_chunked_frame(stream, &payload, "写入 Responses SSE 事件失败").await
}

pub(crate) async fn write_responses_sse_event(stream: &mut TcpStream, event: &Value) -> Result<()> {
    let event_type = event
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("response.event");
    let mut payload = Vec::with_capacity(256);
    payload.extend_from_slice(b"event: ");
    payload.extend_from_slice(event_type.as_bytes());
    payload.extend_from_slice(b"\ndata: ");
    serde_json::to_writer(&mut payload, event).context("序列化 Responses SSE 事件失败")?;
    payload.extend_from_slice(b"\n\n");
    write_chunked_frame(stream, &payload, "写入 Responses SSE 事件失败").await
}

pub(crate) async fn finish_chunked_response(stream: &mut TcpStream) -> Result<()> {
    write_all_with_timeout(stream, b"0\r\n\r\n", "结束 Responses SSE 流失败").await
}

pub(crate) fn responses_event_sequence(response: &Value) -> Result<Vec<Value>> {
    let response_id = response
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("resp_codey");
    let mut created = response.clone();
    if let Some(created) = created.as_object_mut() {
        created.insert(
            "status".to_string(),
            Value::String("in_progress".to_string()),
        );
        created.insert("output".to_string(), Value::Array(Vec::new()));
        created.remove("usage");
    }
    let mut events = vec![json!({"type":"response.created","response":created})];
    for (output_index, item) in response
        .get("output")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let item_id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("item_codey");
        let mut added_item = item.clone();
        if let Some(added_item) = added_item.as_object_mut() {
            added_item.insert(
                "status".to_string(),
                Value::String("in_progress".to_string()),
            );
            match added_item.get("type").and_then(Value::as_str) {
                Some("message") => {
                    added_item.insert("content".to_string(), Value::Array(Vec::new()));
                }
                Some("function_call") => {
                    added_item.insert("arguments".to_string(), Value::String(String::new()));
                }
                Some("tool_search_call") => {
                    added_item.insert(
                        "arguments".to_string(),
                        Value::Object(serde_json::Map::new()),
                    );
                }
                Some("custom_tool_call") => {
                    added_item.insert("input".to_string(), Value::String(String::new()));
                }
                _ => {}
            }
        }
        events.push(json!({
            "type":"response.output_item.added",
            "response_id": response_id,
            "output_index": output_index,
            "item": added_item,
        }));
        match item.get("type").and_then(Value::as_str) {
            Some("message") => {
                append_message_sse_events(&mut events, response_id, item_id, output_index, item)
            }
            Some("function_call") => {
                let arguments = item
                    .get("arguments")
                    .and_then(Value::as_str)
                    .unwrap_or("{}");
                events.push(json!({
                    "type":"response.function_call_arguments.delta",
                    "response_id": response_id,
                    "item_id": item_id,
                    "output_index": output_index,
                    "delta": arguments,
                }));
                events.push(json!({
                    "type":"response.function_call_arguments.done",
                    "response_id": response_id,
                    "item_id": item_id,
                    "output_index": output_index,
                    "arguments": arguments,
                }));
            }
            Some("custom_tool_call") => {
                let input = item.get("input").and_then(Value::as_str).unwrap_or("");
                if !input.is_empty() {
                    events.push(json!({
                        "type":"response.custom_tool_call_input.delta",
                        "response_id": response_id,
                        "item_id": item_id,
                        "output_index": output_index,
                        "delta": input,
                    }));
                }
                events.push(json!({
                    "type":"response.custom_tool_call_input.done",
                    "response_id": response_id,
                    "item_id": item_id,
                    "output_index": output_index,
                    "input": input,
                }));
            }
            _ => {}
        }
        events.push(json!({
            "type":"response.output_item.done",
            "response_id": response_id,
            "output_index": output_index,
            "item": item,
        }));
    }
    let terminal_event = if response.get("status").and_then(Value::as_str) == Some("incomplete") {
        "response.incomplete"
    } else {
        "response.completed"
    };
    events.push(json!({"type":terminal_event,"response":response}));
    Ok(events)
}

fn should_offload_responses_event_sequence(response: &Value) -> bool {
    json_value_reaches_serialized_threshold(response, REQUEST_JSON_OFFLOAD_BYTES)
        && is_multi_thread_runtime()
}

fn run_responses_event_sequence<T>(offload: bool, build: impl FnOnce() -> T) -> T {
    if offload {
        tokio::task::block_in_place(build)
    } else {
        build()
    }
}

pub(crate) fn build_responses_event_sequence(response: &Value) -> Result<Vec<Value>> {
    run_responses_event_sequence(should_offload_responses_event_sequence(response), || {
        responses_event_sequence(response)
    })
}

pub(crate) async fn write_responses_response_as_events<D>(
    downstream: &mut D,
    response: &Value,
) -> Result<()>
where
    D: ResponsesDownstream + ?Sized,
{
    write_responses_response_events(downstream, response).await?;
    downstream.finish_event_stream().await
}

pub(crate) async fn write_responses_response_events<D>(
    downstream: &mut D,
    response: &Value,
) -> Result<()>
where
    D: ResponsesDownstream + ?Sized,
{
    downstream.start_event_stream().await?;
    for event in build_responses_event_sequence(response)? {
        downstream.write_event(&event).await?;
    }
    Ok(())
}

pub(crate) fn append_message_sse_events(
    events: &mut Vec<Value>,
    response_id: &str,
    item_id: &str,
    output_index: usize,
    item: &Value,
) {
    for (content_index, part) in item
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let part_type = part.get("type").and_then(Value::as_str);
        let empty_part = match part_type {
            Some("refusal") => json!({"type":"refusal","refusal":""}),
            _ => json!({"type":"output_text","text":"","annotations":[]}),
        };
        events.push(json!({
            "type":"response.content_part.added",
            "response_id": response_id,
            "item_id": item_id,
            "output_index": output_index,
            "content_index": content_index,
            "part": empty_part,
        }));
        if part_type == Some("refusal") {
            let refusal = part.get("refusal").and_then(Value::as_str).unwrap_or("");
            events.push(json!({
                "type":"response.refusal.delta",
                "response_id": response_id,
                "item_id": item_id,
                "output_index": output_index,
                "content_index": content_index,
                "delta": refusal,
            }));
            events.push(json!({
                "type":"response.refusal.done",
                "response_id": response_id,
                "item_id": item_id,
                "output_index": output_index,
                "content_index": content_index,
                "refusal": refusal,
            }));
        } else {
            let text = part.get("text").and_then(Value::as_str).unwrap_or("");
            events.push(json!({
                "type":"response.output_text.delta",
                "response_id": response_id,
                "item_id": item_id,
                "output_index": output_index,
                "content_index": content_index,
                "delta": text,
            }));
            events.push(json!({
                "type":"response.output_text.done",
                "response_id": response_id,
                "item_id": item_id,
                "output_index": output_index,
                "content_index": content_index,
                "text": text,
            }));
        }
        events.push(json!({
            "type":"response.content_part.done",
            "response_id": response_id,
            "item_id": item_id,
            "output_index": output_index,
            "content_index": content_index,
            "part": part,
        }));
    }
}

pub(crate) fn reason_phrase(status: u16) -> &'static str {
    // Clients key on the numeric status, but a reason phrase such as
    // `429 OK` still misleads log readers and proxies that surface it.
    WebSocketStatusCode::from_u16(status)
        .ok()
        .and_then(|status| status.canonical_reason())
        .unwrap_or("Unknown")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn threshold_response(at_threshold: bool) -> Value {
        let overhead = serde_json::to_vec(&json!({"id":""})).unwrap().len();
        json!({
            "id": "x".repeat(
                REQUEST_JSON_OFFLOAD_BYTES
                    .saturating_sub(overhead)
                    .saturating_sub(1)
                    .saturating_add(usize::from(at_threshold))
            )
        })
    }

    fn representative_response() -> Value {
        json!({
            "id":"resp_test",
            "object":"response",
            "created_at":123,
            "status":"completed",
            "model":"test-model",
            "output":[
                {
                    "id":"msg_test",
                    "type":"message",
                    "status":"completed",
                    "role":"assistant",
                    "content":[
                        {"type":"output_text","text":"hello","annotations":[]},
                        {"type":"refusal","refusal":"no"}
                    ]
                },
                {
                    "id":"fc_test",
                    "type":"function_call",
                    "status":"completed",
                    "call_id":"call_test",
                    "name":"lookup",
                    "arguments":"{\"q\":\"rust\"}"
                }
            ],
            "usage":{"input_tokens":3,"output_tokens":5}
        })
    }

    #[test]
    fn response_offload_threshold_is_straddled() {
        let small = threshold_response(false);
        let large = threshold_response(true);

        assert!(serde_json::to_vec(&small).unwrap().len() < REQUEST_JSON_OFFLOAD_BYTES);
        assert!(serde_json::to_vec(&large).unwrap().len() >= REQUEST_JSON_OFFLOAD_BYTES);
        assert!(!json_value_reaches_serialized_threshold(
            &small,
            REQUEST_JSON_OFFLOAD_BYTES
        ));
        assert!(json_value_reaches_serialized_threshold(
            &large,
            REQUEST_JSON_OFFLOAD_BYTES
        ));
    }

    #[test]
    fn offloaded_event_sequence_preserves_order_and_content() {
        let response = representative_response();
        let inline =
            run_responses_event_sequence(false, || responses_event_sequence(&response).unwrap());
        let offloaded =
            run_responses_event_sequence(true, || responses_event_sequence(&response).unwrap());

        assert_eq!(inline, offloaded);
        assert_eq!(
            inline
                .iter()
                .map(|event| event["type"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec![
                "response.created",
                "response.output_item.added",
                "response.content_part.added",
                "response.output_text.delta",
                "response.output_text.done",
                "response.content_part.done",
                "response.content_part.added",
                "response.refusal.delta",
                "response.refusal.done",
                "response.content_part.done",
                "response.output_item.done",
                "response.output_item.added",
                "response.function_call_arguments.delta",
                "response.function_call_arguments.done",
                "response.output_item.done",
                "response.completed",
            ]
        );
    }

    #[test]
    fn large_responses_offload_only_on_multi_thread_runtime() {
        let small = threshold_response(false);
        let response = threshold_response(true);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let (small_offload, offload, events) = runtime.block_on(async {
            let (runtime_progress, runtime_progress_rx) = std::sync::mpsc::channel();
            tokio::spawn(async move {
                runtime_progress.send(()).unwrap();
            });
            (
                should_offload_responses_event_sequence(&small),
                should_offload_responses_event_sequence(&response),
                run_responses_event_sequence(true, || {
                    runtime_progress_rx
                        .recv_timeout(std::time::Duration::from_secs(1))
                        .expect("block_in_place should let the runtime worker continue");
                    responses_event_sequence(&response).unwrap()
                }),
            )
        });

        assert!(!small_offload);
        assert!(offload);
        assert_eq!(events, responses_event_sequence(&response).unwrap());
    }

    #[test]
    fn current_thread_runtime_falls_back_to_inline_construction() {
        let response = threshold_response(true);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let events = runtime.block_on(async {
            assert!(!should_offload_responses_event_sequence(&response));
            build_responses_event_sequence(&response).unwrap()
        });

        assert_eq!(events, responses_event_sequence(&response).unwrap());
    }
}
