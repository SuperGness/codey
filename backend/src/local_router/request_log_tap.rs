use super::*;
use crate::route_request_log::{
    DETAIL_SCOPES, EventFields, USAGE_INVALID, UsageMeta, detail_scope_id, detail_target_slots,
    usage_put, usage_scalar_mapping,
};

const INVALID_METADATA: &str = "usage_projection_failed";
const METADATA_LIMIT: &str = "usage_projection_limit_exceeded";

/// 流式响应元数据探针：在当前读取循环内同步解析有界字段，不经过队列、锁移交或后台任务。
/// 前序分片与终态严格按到达顺序生效，断流或未闭合 JSON 在 finish/drop 时标记用量不可用。
pub(crate) struct RequestLogResponseTap {
    probe: RouteRequestLogProbe,
    reader: RequestLogMetadataProjector,
    done: bool,
}

impl RequestLogResponseTap {
    pub(crate) fn new(probe: RouteRequestLogProbe) -> Self {
        Self {
            probe,
            reader: RequestLogMetadataProjector::default(),
            done: false,
        }
    }

    pub(crate) fn observe(&mut self, chunk: &[u8]) {
        if self.done {
            return;
        }
        if let Err(reason) = self.reader.observe(chunk, &self.probe, Instant::now()) {
            self.probe.discard_projected_usage(reason);
            self.done = true;
        }
    }

    pub(crate) fn finish(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        if !self.reader.stack.is_empty() {
            self.probe.discard_projected_usage(INVALID_METADATA);
        }
    }
}

impl Drop for RequestLogResponseTap {
    fn drop(&mut self) {
        self.finish();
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

// 只投影协议字段的路径，字段别名、优先级与用量校验统一交给采集器。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Root,
    Response,
    Message,
    Error,
    Usage,
    DetailIn,
    DetailPrompt,
    DetailOut,
    DetailComp,
    Other,
}

impl Scope {
    fn detail_id(self) -> Option<u8> {
        match self {
            Self::DetailIn => Some(0),
            Self::DetailPrompt => Some(1),
            Self::DetailOut => Some(2),
            Self::DetailComp => Some(3),
            _ => None,
        }
    }

    fn is_usage_like(self) -> bool {
        matches!(
            self,
            Self::Usage | Self::DetailIn | Self::DetailPrompt | Self::DetailOut | Self::DetailComp
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldKey {
    None,
    Response,
    Message,
    Usage,
    Type,
    Model,
    ServiceTier,
    Status,
    Error,
    Code,
    Delta,
    Details(u8),
    Slot(u8, u8),
}

fn projected_field(scope: Scope, key: &str) -> FieldKey {
    match scope {
        Scope::Root => match key {
            "response" => FieldKey::Response,
            "message" => FieldKey::Message,
            "usage" => FieldKey::Usage,
            "type" => FieldKey::Type,
            "model" => FieldKey::Model,
            "service_tier" => FieldKey::ServiceTier,
            "status" => FieldKey::Status,
            "error" => FieldKey::Error,
            "code" => FieldKey::Code,
            "delta" => FieldKey::Delta,
            _ => FieldKey::None,
        },
        Scope::Response => match key {
            "usage" => FieldKey::Usage,
            "model" => FieldKey::Model,
            "service_tier" => FieldKey::ServiceTier,
            "status" => FieldKey::Status,
            "error" => FieldKey::Error,
            _ => FieldKey::None,
        },
        Scope::Message => match key {
            "usage" => FieldKey::Usage,
            "model" => FieldKey::Model,
            _ => FieldKey::None,
        },
        Scope::Error => match key {
            "code" => FieldKey::Code,
            "type" => FieldKey::Type,
            _ => FieldKey::None,
        },
        Scope::Usage => {
            if let Some(id) = detail_scope_id(key) {
                FieldKey::Details(id)
            } else if let Some((slot, rank)) = usage_scalar_mapping("usage", key) {
                FieldKey::Slot(slot, rank)
            } else {
                FieldKey::None
            }
        }
        detail => match detail.detail_id() {
            Some(id) => {
                if let Some((slot, _)) = usage_scalar_mapping(DETAIL_SCOPES[id as usize], key) {
                    FieldKey::Slot(slot, 0)
                } else {
                    FieldKey::None
                }
            }
            None => FieldKey::None,
        },
    }
}

fn detail_scope(id: u8) -> Scope {
    match id {
        0 => Scope::DetailIn,
        1 => Scope::DetailPrompt,
        2 => Scope::DetailOut,
        _ => Scope::DetailComp,
    }
}

fn child_scope(parent_key: FieldKey) -> Scope {
    match parent_key {
        FieldKey::Response => Scope::Response,
        FieldKey::Message => Scope::Message,
        FieldKey::Usage => Scope::Usage,
        FieldKey::Error => Scope::Error,
        FieldKey::Details(id) => detail_scope(id),
        _ => Scope::Other,
    }
}

// 字符串只保存 arena 偏移与长度，不分配 String，也不构造 JSON DOM。
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum FieldVal {
    #[default]
    Missing,
    Other,
    Str(usize, usize),
}

impl FieldVal {
    fn as_str(self, arena: &[u8]) -> Option<&str> {
        match self {
            Self::Str(offset, len) => std::str::from_utf8(arena.get(offset..offset + len)?).ok(),
            _ => None,
        }
    }
}

fn pick_field(primary: FieldVal, fallback: FieldVal) -> FieldVal {
    if matches!(primary, FieldVal::Missing) {
        fallback
    } else {
        primary
    }
}

#[derive(Clone, Copy, Default)]
struct GroupMeta {
    usage: UsageMeta,
    type_val: FieldVal,
    model: FieldVal,
    service_tier: FieldVal,
    status: FieldVal,
    code: FieldVal,
    err_code: FieldVal,
    err_kind: FieldVal,
    error_present: bool,
}

impl GroupMeta {
    fn set_field(&mut self, key: FieldKey, val: FieldVal) {
        match key {
            FieldKey::Type => self.type_val = val,
            FieldKey::Model => self.model = val,
            FieldKey::ServiceTier => self.service_tier = val,
            FieldKey::Status => self.status = val,
            FieldKey::Code => self.code = val,
            _ => {}
        }
    }
}

#[derive(Clone, Copy)]
struct Frame {
    scope: Scope,
    array: bool,
    phase: Phase,
    key: FieldKey,
    meta: GroupMeta,
    child_response: GroupMeta,
    child_message: GroupMeta,
}

impl Frame {
    fn new(scope: Scope, array: bool) -> Self {
        let mut meta = GroupMeta::default();
        meta.usage.present = !array && scope == Scope::Usage;
        Self {
            scope,
            array,
            phase: if array {
                Phase::FirstItem
            } else {
                Phase::FirstKey
            },
            key: FieldKey::None,
            meta,
            child_response: GroupMeta::default(),
            child_message: GroupMeta::default(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    FirstKey,
    Key,
    Colon,
    FirstItem,
    Value,
    AfterValue,
}

// null 值从不覆盖已有非 null 值，与采集器忽略 null 字段的合并规则一致。
fn apply_non_null(frame: &mut Frame, key: FieldKey, val: FieldVal) {
    match key {
        FieldKey::Slot(slot, rank) => {
            usage_put(
                &mut frame.meta.usage.slots[slot as usize],
                rank,
                USAGE_INVALID,
            );
        }
        FieldKey::Details(id) => {
            for &idx in detail_target_slots(id) {
                frame.meta.usage.slots[idx] = Some((0, USAGE_INVALID));
            }
        }
        FieldKey::Usage => frame.meta.usage = UsageMeta::invalid_shape(),
        FieldKey::Error => {
            frame.meta.err_code = FieldVal::Missing;
            frame.meta.err_kind = FieldVal::Missing;
            frame.meta.error_present = true;
        }
        FieldKey::Response => frame.child_response = GroupMeta::default(),
        FieldKey::Message => frame.child_message = GroupMeta::default(),
        _ => frame.meta.set_field(key, val),
    }
}

fn stores_string(key: FieldKey) -> bool {
    matches!(
        key,
        FieldKey::Type
            | FieldKey::Model
            | FieldKey::ServiceTier
            | FieldKey::Status
            | FieldKey::Code
    )
}

fn absorb_child(parent: &mut Frame, closed: &Frame) {
    parent.phase = Phase::AfterValue;
    let key = std::mem::replace(&mut parent.key, FieldKey::None);
    match key {
        FieldKey::None => {}
        FieldKey::Response => {
            parent.child_response = if !closed.array && closed.scope == Scope::Response {
                closed.meta
            } else {
                GroupMeta::default()
            };
        }
        FieldKey::Message => {
            parent.child_message = if !closed.array && closed.scope == Scope::Message {
                closed.meta
            } else {
                GroupMeta::default()
            };
        }
        FieldKey::Usage => {
            parent.meta.usage = if !closed.array && closed.scope == Scope::Usage {
                closed.meta.usage
            } else {
                UsageMeta::invalid_shape()
            };
        }
        FieldKey::Error => {
            parent.meta.error_present = true;
            if !closed.array && closed.scope == Scope::Error {
                parent.meta.err_code = closed.meta.code;
                parent.meta.err_kind = closed.meta.type_val;
            } else {
                parent.meta.err_code = FieldVal::Missing;
                parent.meta.err_kind = FieldVal::Missing;
            }
        }
        FieldKey::Details(id) => {
            let valid = !closed.array && closed.scope.detail_id() == Some(id);
            for &idx in detail_target_slots(id) {
                parent.meta.usage.slots[idx] = if valid {
                    closed.meta.usage.slots[idx]
                } else {
                    Some((0, USAGE_INVALID))
                };
            }
        }
        other => apply_non_null(parent, other, FieldVal::Other),
    }
}

fn emit_projected(
    probe: &RouteRequestLogProbe,
    at: Instant,
    closed: Frame,
    arena: &[u8],
    quarters: u64,
) {
    let meta = closed.meta;
    let response = closed.child_response;
    let message = closed.child_message;
    let event_type = meta.type_val.as_str(arena);
    if quarters > 0 && event_type.is_some_and(responses_event_type_has_user_content) {
        probe.mark_first_downstream_content_at(at);
    }
    let usage_meta = if response.usage.present {
        response.usage
    } else if meta.usage.present {
        meta.usage
    } else {
        message.usage
    };
    let model = pick_field(response.model, pick_field(message.model, meta.model)).as_str(arena);
    if let Some(model) = model {
        probe.observe_upstream_response_model(model);
    }
    let error_code = [
        response.err_code,
        response.err_kind,
        meta.err_code,
        meta.err_kind,
        meta.code,
    ]
    .into_iter()
    .filter_map(|val| val.as_str(arena))
    .map(str::trim)
    .find(|text| !text.is_empty());
    let fields = EventFields {
        event_type,
        usage: usage_meta.present.then_some(usage_meta),
        service_tier: pick_field(response.service_tier, meta.service_tier).as_str(arena),
        model,
        status: pick_field(response.status, meta.status).as_str(arena),
        error_code,
        metadata_present: usage_meta.present
            || !matches!(meta.status, FieldVal::Missing)
            || meta.error_present
            || !matches!(response.status, FieldVal::Missing)
            || response.error_present,
    };
    probe.observe_projected(&fields, quarters, at);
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

const ARENA_COMPACT_BYTES: usize = 16 * 1024;

// 每次检查 8 字节。扫描 JSON 字符串时还需停在未转义的控制字符上。
#[inline]
fn find_either<const CHECK_CONTROLS: bool>(bytes: &[u8], a: u8, b: u8) -> Option<usize> {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGHS: u64 = 0x8080_8080_8080_8080;
    #[inline]
    fn high_bits_of_zero(x: u64) -> u64 {
        x.wrapping_sub(ONES) & !x & HIGHS
    }
    let pa = ONES * u64::from(a);
    let pb = ONES * u64::from(b);
    let mut i = 0;
    while i + 8 <= bytes.len() {
        let word = u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        let mut mask = high_bits_of_zero(word ^ pa) | high_bits_of_zero(word ^ pb);
        if CHECK_CONTROLS {
            mask |= word.wrapping_sub(ONES * 0x20) & !word & HIGHS;
        }
        if mask != 0 {
            return Some(i + (mask.trailing_zeros() as usize / 8));
        }
        i += 8;
    }
    bytes[i..]
        .iter()
        .position(|&byte| byte == a || byte == b || (CHECK_CONTROLS && byte < b' '))
        .map(|n| i + n)
}

pub(crate) struct RequestLogMetadataProjector {
    stack: Vec<Frame>,
    arena: Vec<u8>,
    compact_buf: Vec<u8>,
    scratch: Vec<u8>,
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

impl Default for RequestLogMetadataProjector {
    fn default() -> Self {
        Self {
            stack: Vec::with_capacity(16),
            arena: Vec::with_capacity(512),
            compact_buf: Vec::new(),
            scratch: Vec::new(),
            line: WireLine::default(),
            in_string: false,
            escaped: false,
            string: Vec::new(),
            overflow: false,
            scalar: false,
            event_type_has_output_delta: false,
            event_delta_quarters: 0,
            delta_counter: ProjectedDeltaCounter::default(),
        }
    }
}

impl RequestLogMetadataProjector {
    pub(crate) fn observe(
        &mut self,
        bytes: &[u8],
        probe: &RouteRequestLogProbe,
        at: Instant,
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
                            i += find_either::<false>(&bytes[i..], b'\r', b'\n')
                                .unwrap_or(bytes.len() - i);
                            continue;
                        }
                        _ => {}
                    }
                }
            }
            if self.stack.is_empty() {
                if byte == b'{' {
                    self.arena.clear();
                    self.event_delta_quarters = 0;
                    self.stack.push(Frame::new(Scope::Root, false));
                } else if self.line == WireLine::Raw && !byte.is_ascii_whitespace() {
                    return Err(INVALID_METADATA);
                }
                continue;
            }
            let depth = self.stack.len();
            if self.in_string {
                let top = self.stack.last().unwrap();
                let delta = !matches!(top.phase, Phase::Key | Phase::FirstKey)
                    && top.key == FieldKey::Delta;
                if !self.escaped && byte == b'"' {
                    self.in_string = false;
                    if delta {
                        self.event_delta_quarters = self.delta_counter.quarters;
                        let frame = self.stack.last_mut().unwrap();
                        frame.key = FieldKey::None;
                        frame.phase = Phase::AfterValue;
                    } else if matches!(top.phase, Phase::Key | Phase::FirstKey) {
                        let key = if self.overflow || top.scope == Scope::Other {
                            FieldKey::None
                        } else {
                            let text = decoded_field(&self.string, &mut self.scratch)?;
                            projected_field(top.scope, text)
                        };
                        let frame = self.stack.last_mut().unwrap();
                        frame.key = key;
                        frame.phase = Phase::Colon;
                    } else {
                        let frame = self.stack.last_mut().unwrap();
                        let key = std::mem::replace(&mut frame.key, FieldKey::None);
                        frame.phase = Phase::AfterValue;
                        if self.overflow
                            && (key == FieldKey::Usage
                                || (key != FieldKey::None && frame.scope.is_usage_like()))
                        {
                            return Err(METADATA_LIMIT);
                        }
                        if !self.overflow && stores_string(key) {
                            let text = decoded_field(&self.string, &mut self.scratch)?;
                            let len = text.len();
                            let offset = self.arena.len();
                            self.arena.extend_from_slice(text.as_bytes());
                            apply_non_null(frame, key, FieldVal::Str(offset, len));
                        } else {
                            apply_non_null(frame, key, FieldVal::Other);
                        }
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
                    let end = find_either::<true>(&bytes[i..], b'"', b'\\')
                        .map_or(bytes.len(), |n| i + n);
                    if delta {
                        self.delta_counter.observe_plain_bytes(&bytes[i - 1..end]);
                    }
                    i = end;
                }
                if !delta && !self.overflow && self.stack.last().unwrap().scope != Scope::Other {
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
                let key = self.stack.last().unwrap().key;
                if !byte.is_ascii_whitespace() && !matches!(byte, b',' | b'}' | b']') {
                    if key != FieldKey::None {
                        if self.string.len() >= REQUEST_LOG_USAGE_SCALAR_BYTES {
                            return Err(INVALID_METADATA);
                        }
                        self.string.push(byte);
                    }
                    continue;
                }
                if key != FieldKey::None {
                    let frame = self.stack.last_mut().unwrap();
                    match parse_json_scalar(&self.string)? {
                        ScalarToken::Null => {}
                        ScalarToken::Count(n) => {
                            if let FieldKey::Slot(slot, rank) = key {
                                usage_put(&mut frame.meta.usage.slots[slot as usize], rank, n);
                            } else {
                                apply_non_null(frame, key, FieldVal::Other);
                            }
                        }
                        ScalarToken::NonCount => apply_non_null(frame, key, FieldVal::Other),
                    }
                }
                self.scalar = false;
                let frame = self.stack.last_mut().unwrap();
                frame.phase = Phase::AfterValue;
                frame.key = FieldKey::None;
            }
            if byte.is_ascii_whitespace() {
                continue;
            }
            let frame = self.stack.last().unwrap();
            match (frame.phase, byte) {
                (Phase::Key | Phase::FirstKey | Phase::FirstItem | Phase::Value, b'"') => {
                    if self.arena.len() > ARENA_COMPACT_BYTES {
                        self.compact_arena();
                    }
                    self.in_string = true;
                    self.string.clear();
                    self.overflow = false;
                    self.delta_counter = ProjectedDeltaCounter::default();
                }
                (Phase::Colon, b':') => {
                    self.stack.last_mut().unwrap().phase = Phase::Value;
                }
                (Phase::AfterValue, b',') => {
                    let frame = self.stack.last_mut().unwrap();
                    frame.phase = if frame.array {
                        Phase::Value
                    } else {
                        Phase::Key
                    };
                }
                (Phase::FirstItem | Phase::Value, b'{' | b'[') => {
                    if depth >= REQUEST_LOG_USAGE_NESTING_DEPTH {
                        return Err(METADATA_LIMIT);
                    }
                    let parent_key = frame.key;
                    let array = byte == b'[';
                    self.stack.push(Frame::new(
                        if array {
                            Scope::Other
                        } else {
                            child_scope(parent_key)
                        },
                        array,
                    ));
                }
                (Phase::AfterValue | Phase::FirstKey | Phase::FirstItem, b'}' | b']') => {
                    if frame.array != (byte == b']') {
                        return Err(INVALID_METADATA);
                    }
                    let closed = self.stack.pop().unwrap();
                    if let Some(parent) = self.stack.last_mut() {
                        absorb_child(parent, &closed);
                    } else {
                        self.event_type_has_output_delta = closed
                            .meta
                            .type_val
                            .as_str(&self.arena)
                            .is_some_and(crate::route_request_log::is_output_delta_event);
                        emit_projected(probe, at, closed, &self.arena, self.event_delta_quarters);
                    }
                }
                (Phase::FirstItem | Phase::Value, b'-' | b'0'..=b'9' | b'n' | b'f' | b't') => {
                    self.scalar = true;
                    self.string.clear();
                    if frame.key != FieldKey::None {
                        self.string.push(byte);
                    }
                }
                _ => return Err(INVALID_METADATA),
            }
        }
        Ok(())
    }

    /// arena 只追加不回收会导致重复覆盖 model/status 的单帧把堆内存撑到帧大小；
    /// 超过阈值时按存活栈帧引用的字符串重建并重映射偏移（相同切片去重）。
    fn compact_arena(&mut self) {
        self.compact_buf.clear();
        let mut remap: Vec<((usize, usize), usize)> = Vec::new();
        for frame in &mut self.stack {
            let fields = [
                &mut frame.meta,
                &mut frame.child_response,
                &mut frame.child_message,
            ];
            for meta in fields {
                for val in [
                    &mut meta.type_val,
                    &mut meta.model,
                    &mut meta.service_tier,
                    &mut meta.status,
                    &mut meta.code,
                    &mut meta.err_code,
                    &mut meta.err_kind,
                ] {
                    if let FieldVal::Str(offset, len) = *val {
                        let new_offset = if let Some((_, new_off)) = remap
                            .iter()
                            .find(|((off, l), _)| *off == offset && *l == len)
                        {
                            *new_off
                        } else {
                            let new_off = self.compact_buf.len();
                            self.compact_buf
                                .extend_from_slice(&self.arena[offset..offset + len]);
                            remap.push(((offset, len), new_off));
                            new_off
                        };
                        *val = FieldVal::Str(new_offset, len);
                    }
                }
            }
        }
        std::mem::swap(&mut self.arena, &mut self.compact_buf);
    }
}

fn decoded_field<'a>(
    bytes: &'a [u8],
    scratch: &'a mut Vec<u8>,
) -> std::result::Result<&'a str, &'static str> {
    if !bytes.contains(&b'\\') {
        if bytes.iter().any(|b| *b < 0x20) {
            return Err(INVALID_METADATA);
        }
        return std::str::from_utf8(bytes).map_err(|_| INVALID_METADATA);
    }
    decode_escaped_into(bytes, scratch)?;
    std::str::from_utf8(scratch).map_err(|_| INVALID_METADATA)
}

fn decode_escaped_into(raw: &[u8], out: &mut Vec<u8>) -> std::result::Result<(), &'static str> {
    out.clear();
    let mut i = 0;
    while i < raw.len() {
        let byte = raw[i];
        if byte != b'\\' {
            if byte < 0x20 {
                return Err(INVALID_METADATA);
            }
            out.push(byte);
            i += 1;
            continue;
        }
        let esc = *raw.get(i + 1).ok_or(INVALID_METADATA)?;
        i += 2;
        match esc {
            b'"' => out.push(b'"'),
            b'\\' => out.push(b'\\'),
            b'/' => out.push(b'/'),
            b'b' => out.push(0x08),
            b'f' => out.push(0x0c),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'u' => {
                let hi = hex_u16(raw.get(i..i + 4).ok_or(INVALID_METADATA)?)?;
                i += 4;
                let code = if (0xd800..=0xdbff).contains(&hi) {
                    if raw.get(i..i + 2) != Some(b"\\u") {
                        return Err(INVALID_METADATA);
                    }
                    let lo = hex_u16(raw.get(i + 2..i + 6).ok_or(INVALID_METADATA)?)?;
                    if !(0xdc00..=0xdfff).contains(&lo) {
                        return Err(INVALID_METADATA);
                    }
                    i += 6;
                    0x10000 + ((u32::from(hi) - 0xd800) << 10) + (u32::from(lo) - 0xdc00)
                } else if (0xdc00..=0xdfff).contains(&hi) {
                    return Err(INVALID_METADATA);
                } else {
                    u32::from(hi)
                };
                let ch = char::from_u32(code).ok_or(INVALID_METADATA)?;
                let mut buf = [0_u8; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            }
            _ => return Err(INVALID_METADATA),
        }
    }
    std::str::from_utf8(out)
        .map(|_| ())
        .map_err(|_| INVALID_METADATA)
}

fn hex_u16(bytes: &[u8]) -> std::result::Result<u16, &'static str> {
    if bytes.len() != 4 {
        return Err(INVALID_METADATA);
    }
    let mut value = 0_u16;
    for &b in bytes {
        let digit = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => return Err(INVALID_METADATA),
        };
        value = (value << 4) | u16::from(digit);
    }
    Ok(value)
}

enum ScalarToken {
    Null,
    Count(u64),
    NonCount,
}

/// 标准库严格 JSON 标量校验：不建 Value DOM，数字只接受无符号整数作为 Token。
fn parse_json_scalar(raw: &[u8]) -> std::result::Result<ScalarToken, &'static str> {
    if raw == b"null" {
        return Ok(ScalarToken::Null);
    }
    if raw == b"true" || raw == b"false" {
        return Ok(ScalarToken::NonCount);
    }
    let mut i = 0;
    let negative = raw.first() == Some(&b'-');
    if negative {
        i += 1;
    }
    let digits_start = i;
    while i < raw.len() && raw[i].is_ascii_digit() {
        i += 1;
    }
    let digits = &raw[digits_start..i];
    if digits.is_empty() || (digits.len() > 1 && digits[0] == b'0') {
        return Err(INVALID_METADATA);
    }
    let mut integer_only = true;
    if raw.get(i) == Some(&b'.') {
        integer_only = false;
        i += 1;
        let frac_start = i;
        while i < raw.len() && raw[i].is_ascii_digit() {
            i += 1;
        }
        if i == frac_start {
            return Err(INVALID_METADATA);
        }
    }
    if matches!(raw.get(i), Some(b'e' | b'E')) {
        integer_only = false;
        i += 1;
        if matches!(raw.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let exp_start = i;
        while i < raw.len() && raw[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return Err(INVALID_METADATA);
        }
    }
    if i != raw.len() {
        return Err(INVALID_METADATA);
    }
    if integer_only && !negative {
        let mut value = 0_u64;
        let mut overflow = false;
        for &digit in digits {
            value = match value
                .checked_mul(10)
                .and_then(|v| v.checked_add(u64::from(digit - b'0')))
            {
                Some(next) => next,
                None => {
                    overflow = true;
                    break;
                }
            };
        }
        if !overflow && value <= i64::MAX as u64 {
            return Ok(ScalarToken::Count(value));
        }
    }
    Ok(ScalarToken::NonCount)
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
            json!({"input_tokens":-1}),
        ] {
            // 不预置同名 rank 0 字段，避免 put_ranked 优先级把待测别名遮蔽（遮蔽语义单独验证）。
            let mut usage = json!({"output_tokens":5});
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

        // 高优先级 input_tokens 存在时遮蔽低优先级 prompt_tokens：投影与 from_value 必须同结果。
        let wire = br#"{"type":"response.completed","response":{"usage":{"input_tokens":11,"prompt_tokens":-1,"output_tokens":5}}}"#;
        let projected_probe = RouteRequestLogProbe::detached_test_probe();
        let mut tap = RequestLogResponseTap::new(projected_probe.clone());
        tap.observe(&Bytes::from_static(wire));
        tap.finish();
        let value_probe = RouteRequestLogProbe::detached_test_probe();
        value_probe.observe_event(&serde_json::from_slice::<Value>(wire).unwrap());
        for probe in [&projected_probe, &value_probe] {
            assert_eq!(probe.token_usage_for_test().input_tokens, Some(11));
            assert_eq!(probe.token_usage_for_test().total_tokens, Some(16));
            assert_eq!(probe.projected_metadata_for_test().2, None);
        }
    }

    #[test]
    fn find_either_swar_matches_linear_scan_across_alignments_and_high_bytes() {
        let needles = [(b'"', b'\\'), (b'\r', b'\n'), (b'\r', b'\r'), (0x80, 0xff)];
        for offset in 0..=17 {
            for len in 0..=70 {
                let mut buf = vec![0x61_u8; offset + len];
                for (seed, (a, b)) in needles.into_iter().enumerate() {
                    for &byte in &[0_u8, 0x7f, 0x80, 0xff, b'"', b'\\', b'\r', b'\n', b'a'] {
                        buf.fill(byte);
                        assert_eq!(
                            find_either::<false>(&buf[offset..offset + len], a, b),
                            buf[offset..offset + len]
                                .iter()
                                .position(|&x| x == a || x == b),
                            "all-{byte:#x} offset={offset} len={len} seed={seed}"
                        );
                    }
                    // 伪随机填充（含 0x00 和高位字节）再逐位置植入命中字节。
                    let mut state = (offset * 131 + len * 17 + seed + 1) as u64;
                    for slot in &mut buf[offset..offset + len] {
                        state ^= state << 13;
                        state ^= state >> 7;
                        state ^= state << 17;
                        *slot = state as u8;
                    }
                    for pos in 0..=len {
                        let mut copy = buf.clone();
                        if pos < len {
                            copy[offset + pos] = a;
                            assert_eq!(
                                find_either::<false>(&copy[offset..offset + len], a, b),
                                copy[offset..offset + len]
                                    .iter()
                                    .position(|&x| x == a || x == b),
                                "pos={pos} offset={offset} len={len}"
                            );
                        } else {
                            assert_eq!(
                                find_either::<false>(&copy[offset..offset + len], a, b),
                                copy[offset..offset + len]
                                    .iter()
                                    .position(|&x| x == a || x == b),
                            );
                        }
                        if len > 2 {
                            let tail = len - 1;
                            let first = (pos * 7) % len;
                            copy[offset + first] = b;
                            copy[offset + tail] = a;
                            assert_eq!(
                                find_either::<false>(&copy[offset..offset + len], a, b),
                                copy[offset..offset + len]
                                    .iter()
                                    .position(|&x| x == a || x == b),
                                "multi-hit pos={pos} first={first} offset={offset} len={len}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn control_bytes_in_strings_fail_at_every_chunk_boundary() {
        for byte in 0..b' ' {
            for prefix in [r#"data: {"delta":"abcdefghijk"#, r#"{"model":"a"#] {
                let wire = format!(
                    "{prefix}{}: \", \"usage\":{{\"total_tokens\":9}}}}\r\n",
                    char::from(byte)
                );
                let bytes = wire.as_bytes();
                for cut in 0..=bytes.len() {
                    let probe = RouteRequestLogProbe::detached_test_probe();
                    let mut tap = RequestLogResponseTap::new(probe.clone());
                    tap.observe(&bytes[..cut]);
                    tap.observe(&bytes[cut..]);
                    tap.finish();
                    assert_eq!(
                        probe.projected_metadata_for_test().2.as_deref(),
                        Some(INVALID_METADATA),
                        "byte={byte} cut={cut}"
                    );
                    assert_eq!(probe.token_usage_for_test().total_tokens, None);
                }
            }
        }
    }

    #[test]
    fn overlong_fields_cannot_restore_previous_usage_or_fallback_model() {
        let long = "x".repeat(REQUEST_LOG_METADATA_STRING_BYTES + 1);
        for event in [
            json!({"usage":long}),
            json!({"response":{"usage":long}}),
            json!({"message":{"usage":long}}),
        ] {
            let wire = format!("data: {{\"usage\":{{\"total_tokens\":7}}}}\n\ndata: {event}\n\n");
            for size in [1, 13, wire.len()] {
                let probe = RouteRequestLogProbe::detached_test_probe();
                let mut tap = RequestLogResponseTap::new(probe.clone());
                for chunk in wire.as_bytes().chunks(size) {
                    tap.observe(chunk);
                }
                tap.finish();
                assert_eq!(probe.token_usage_for_test().total_tokens, None);
                assert_eq!(
                    probe.projected_metadata_for_test().2.as_deref(),
                    Some(METADATA_LIMIT)
                );
            }
        }

        let event = json!({"model":"fallback","status":"failed",
            "response":{"model":long,"status":long,"usage":{"total_tokens":7}}});
        let probe = RouteRequestLogProbe::detached_test_probe();
        let mut tap = RequestLogResponseTap::new(probe.clone());
        tap.observe(&serde_json::to_vec(&event).unwrap());
        tap.finish();
        assert_eq!(probe.upstream_response_model_for_test(), None);
        assert_eq!(probe.projected_metadata_for_test().0, None);
        assert_eq!(probe.token_usage_for_test().total_tokens, Some(7));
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

    #[test]
    fn sync_tap_handles_high_volume_chunks_without_dropping_terminal_usage() {
        let probe = RouteRequestLogProbe::detached_test_probe();
        let mut tap = RequestLogResponseTap::new(probe.clone());
        let early = Bytes::from_static(
            b"data: {\"type\":\"response.created\",\"response\":{\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n",
        );
        for _ in 0..5_000 {
            tap.observe(&early);
        }
        tap.observe(&Bytes::from_static(
            b"data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":10,\"output_tokens\":7}}}\n\n",
        ));
        tap.finish();
        assert_eq!(probe.token_usage_for_test().total_tokens, Some(17));
        assert_eq!(probe.projected_metadata_for_test().2, None);
    }

    #[test]
    fn sync_tap_dropping_with_open_terminal_clears_preliminary_usage() {
        for via_finish in [true, false] {
            let probe = RouteRequestLogProbe::detached_test_probe();
            let mut tap = RequestLogResponseTap::new(probe.clone());
            tap.observe(&Bytes::from_static(
                b"data: {\"response\":{\"usage\":{\"total_tokens\":1}}}\n\n",
            ));
            assert_eq!(probe.token_usage_for_test().total_tokens, Some(1));
            tap.observe(&Bytes::from_static(
                br#"data: {"type":"response.completed","response":{"usage":{"input_tokens":11"#,
            ));
            if via_finish {
                tap.finish();
                assert_eq!(
                    probe.projected_metadata_for_test().2.as_deref(),
                    Some("usage_projection_failed")
                );
            }
            drop(tap);
            assert_eq!(probe.token_usage_for_test().total_tokens, None);
            assert_eq!(
                probe.projected_metadata_for_test().2.as_deref(),
                Some("usage_projection_failed")
            );
        }
    }

    fn strip_nulls(value: &Value) -> Value {
        match value {
            Value::Object(map) => Value::Object(
                map.iter()
                    .filter(|(_, v)| !v.is_null())
                    .map(|(k, v)| (k.clone(), strip_nulls(v)))
                    .collect(),
            ),
            Value::Array(items) => Value::Array(items.iter().map(strip_nulls).collect()),
            other => other.clone(),
        }
    }

    fn next_rand(state: &mut u64) -> u64 {
        *state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        *state >> 33
    }

    fn random_usage_value(rand: &mut u64) -> Value {
        let keys = [
            "input_tokens",
            "prompt_tokens",
            "inputTokens",
            "output_tokens",
            "completion_tokens",
            "outputTokens",
            "total_tokens",
            "totalTokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
            "reasoning_tokens",
        ];
        let mut map = serde_json::Map::new();
        for key in keys {
            if !next_rand(rand).is_multiple_of(3) {
                let choice = next_rand(rand) % 8;
                let val = match choice {
                    0 => Value::Null,
                    1 => json!(-1),
                    2 => json!("12"),
                    3 => json!(i64::MAX as u64 + 1),
                    4 => json!({"cached_tokens": 3}),
                    _ => json!(next_rand(rand) % 50_000),
                };
                map.insert(key.to_owned(), val);
            }
        }
        for (key, inner) in [
            ("input_tokens_details", "cached_tokens"),
            ("prompt_tokens_details", "cache_write_tokens"),
            ("output_tokens_details", "reasoning_tokens"),
            ("completion_tokens_details", "reasoning_tokens"),
        ] {
            if next_rand(rand).is_multiple_of(2) {
                let val = match next_rand(rand) % 6 {
                    0 => Value::Null,
                    1 => json!([]),
                    2 => json!({ inner: -5 }),
                    3 => json!({ inner: Value::Null }),
                    _ => json!({ inner: next_rand(rand) % 1_000, "unknown": "bad" }),
                };
                map.insert(key.to_owned(), val);
            }
        }
        Value::Object(map)
    }

    fn random_field_value(rand: &mut u64) -> Value {
        match next_rand(rand) % 7 {
            0 => Value::Null,
            1 => json!(42),
            2 => json!([]),
            3 => json!({"nested": "value"}),
            4 => json!(""),
            5 => json!("  default  "),
            _ => json!(format!("m-{}", next_rand(rand) % 7)),
        }
    }

    #[test]
    fn projected_stream_matches_value_oracle_across_random_shapes_and_jitter_splits() {
        let mut rand = 0x9e3779b97f4a7c15_u64;
        let types = [
            "response.completed",
            "response.failed",
            "response.incomplete",
            "response.output_text.delta",
            "response.created",
            "error",
        ];
        for case in 0..800 {
            let mut event = serde_json::Map::new();
            if !next_rand(&mut rand).is_multiple_of(8) {
                event.insert(
                    "type".into(),
                    json!(types[(next_rand(&mut rand) as usize) % types.len()]),
                );
            }
            for (key, val) in [
                ("usage", random_usage_value(&mut rand)),
                ("model", random_field_value(&mut rand)),
                ("service_tier", random_field_value(&mut rand)),
                ("status", random_field_value(&mut rand)),
                ("code", random_field_value(&mut rand)),
                ("delta", json!("abcdef")),
            ] {
                if next_rand(&mut rand).is_multiple_of(3) {
                    event.insert(key.into(), val);
                }
            }
            if !next_rand(&mut rand).is_multiple_of(4) {
                event.insert(
                    "error".into(),
                    match next_rand(&mut rand) % 5 {
                        0 => json!("oops"),
                        1 => json!({"code": random_field_value(&mut rand), "type": random_field_value(&mut rand)}),
                        2 => json!(null),
                        _ => json!({"code": format!("e{}", next_rand(&mut rand) % 5)}),
                    },
                );
            }
            for (key, usage) in [("response", true), ("message", true), ("metadata", false)] {
                if next_rand(&mut rand).is_multiple_of(2) {
                    let mut obj = serde_json::Map::new();
                    if usage {
                        obj.insert("usage".into(), random_usage_value(&mut rand));
                    }
                    obj.insert("model".into(), random_field_value(&mut rand));
                    if usage {
                        obj.insert("service_tier".into(), random_field_value(&mut rand));
                        obj.insert("status".into(), random_field_value(&mut rand));
                        obj.insert(
                            "error".into(),
                            json!({"code": random_field_value(&mut rand), "type": random_field_value(&mut rand)}),
                        );
                    }
                    event.insert(key.into(), Value::Object(obj));
                }
            }
            let event = Value::Object(event);
            let mut wire = Vec::new();
            if case % 2 == 0 {
                wire.extend_from_slice(b": heartbeat\r\ndata: ");
                wire.extend_from_slice(&serde_json::to_vec(&event).unwrap());
                wire.extend_from_slice(b"\r\n\r\n");
            } else {
                wire.extend_from_slice(&serde_json::to_vec(&event).unwrap());
            }

            let oracle_value = strip_nulls(&event);
            let probe_a = RouteRequestLogProbe::detached_test_probe();
            let probe_b = RouteRequestLogProbe::detached_test_probe();
            let mut projector = RequestLogMetadataProjector::default();
            let mut pos = 0;
            while pos < wire.len() {
                let step = (next_rand(&mut rand) as usize) % 23 + 1;
                let end = (pos + step).min(wire.len());
                projector
                    .observe(&wire[pos..end], &probe_a, Instant::now())
                    .unwrap_or_else(|err| panic!("case {case} projection failed: {err}"));
                pos = end;
            }
            probe_b.observe_event_at(&oracle_value, Instant::now());
            assert_eq!(
                probe_a.token_usage_for_test(),
                probe_b.token_usage_for_test(),
                "usage mismatch case {case}: {event}"
            );
            assert_eq!(
                probe_a.projected_metadata_for_test(),
                probe_b.projected_metadata_for_test(),
                "metadata mismatch case {case}: {event}"
            );
            assert_eq!(
                probe_a.service_tier_for_test(),
                probe_b.service_tier_for_test(),
                "service_tier mismatch case {case}: {event}"
            );
            assert_eq!(
                probe_a.upstream_response_model_for_test(),
                probe_b.upstream_response_model_for_test(),
                "model mismatch case {case}: {event}"
            );
        }
    }

    #[test]
    fn projector_extreme_inputs_fail_closed_without_panics_or_unbounded_memory() {
        let probe = RouteRequestLogProbe::detached_test_probe();
        // 非法 UTF-8、控制字符、错误括号、未闭合转义都不能 panic。
        let bad_inputs: Vec<Vec<u8>> = vec![
            b"{\"model\":\"\xff\xfe\"}".to_vec(),
            b"{\"model\":\"a\x01b\"}".to_vec(),
            b"{\"usage\":]}".to_vec(),
            br#"{"type":"bad\uZZZZ"}"#.to_vec(),
            br#"{"model":"lone\udc00"}"#.to_vec(),
            b"{\"usage\":12x}".to_vec(),
            b"{\"usage\":3}}garbage".to_vec(),
            br#"{"type":"bad\q"}"#.to_vec(),
        ];
        for bytes in bad_inputs {
            let mut projector = RequestLogMetadataProjector::default();
            let result = projector.observe(&bytes, &probe, Instant::now());
            assert!(result.is_err(), "expected error for {bytes:?}");
        }

        // 数值槽收到字符串（含非法转义）走语义 invalid_token_usage，绝不静默按正常用量入账。
        let probe = RouteRequestLogProbe::detached_test_probe();
        let mut tap = RequestLogResponseTap::new(probe.clone());
        tap.observe(&Bytes::from_static(
            b"{\"type\":\"response.completed\",\"usage\":{\"input_tokens\":\"\\uZZZZ\",\"output_tokens\":3}}",
        ));
        tap.finish();
        assert_eq!(probe.token_usage_for_test().total_tokens, None);
        assert_eq!(
            probe.projected_metadata_for_test().2.as_deref(),
            Some("invalid_token_usage")
        );

        // usage 内的超长字符串触发明确的限额错误，且与已提交的前序用量隔离。
        let probe = RouteRequestLogProbe::detached_test_probe();
        let mut tap = RequestLogResponseTap::new(probe.clone());
        tap.observe(&Bytes::from_static(
            b"data: {\"usage\":{\"input_tokens\":5}}\n\n",
        ));
        let overlong = format!(
            "data: {{\"usage\":{{\"input_tokens\":\"{}\"}}}}\n\n",
            "x".repeat(REQUEST_LOG_METADATA_STRING_BYTES * 2)
        );
        tap.observe(&Bytes::from(overlong.into_bytes()));
        tap.observe(&Bytes::from_static(
            b"data: {\"usage\":{\"input_tokens\":99}}\n\n",
        ));
        tap.finish();
        assert_eq!(probe.token_usage_for_test().total_tokens, None);
        assert_eq!(
            probe.projected_metadata_for_test().2.as_deref(),
            Some("usage_projection_limit_exceeded")
        );

        // 深度上限边界：恰好 64 个嵌套对象通过，65 个及以上返回限额原因。
        for (depth, should_fail) in [
            (REQUEST_LOG_USAGE_NESTING_DEPTH, false),
            (REQUEST_LOG_USAGE_NESTING_DEPTH + 1, true),
            (200, true),
        ] {
            let mut projector = RequestLogMetadataProjector::default();
            let mut bytes = Vec::new();
            for _ in 0..depth {
                bytes.extend_from_slice(b"{\"a\":");
            }
            bytes.extend_from_slice(b"1");
            bytes.extend(std::iter::repeat_n(b'}', depth));
            let result = projector.observe(&bytes, &probe, Instant::now());
            assert_eq!(
                result.is_err(),
                should_fail,
                "nested object count {depth}: {result:?}"
            );
            if should_fail {
                assert_eq!(result, Err(METADATA_LIMIT), "depth {depth}");
            }
        }

        // 重复键 + null 回退：null 不抹掉已写入的合法值，非法值覆盖旧值必须整体报 invalid。
        for (body, expected_input, expect_reason) in [
            (
                r#"{"usage":{"input_tokens":5,"input_tokens":null}}"#,
                Some(5),
                None,
            ),
            (
                r#"{"usage":{"input_tokens":"bad","input_tokens":7}}"#,
                Some(7),
                None,
            ),
            (
                r#"{"usage":{"input_tokens":7,"input_tokens":"bad"}}"#,
                None,
                Some("invalid_token_usage"),
            ),
        ] {
            let p = RouteRequestLogProbe::detached_test_probe();
            let mut tap = RequestLogResponseTap::new(p.clone());
            for chunk in body.as_bytes().chunks(2) {
                tap.observe(&Bytes::from(chunk.to_vec()));
            }
            tap.finish();
            assert_eq!(
                p.token_usage_for_test().input_tokens,
                expected_input,
                "{body}"
            );
            assert_eq!(
                p.projected_metadata_for_test().2.as_deref(),
                expect_reason,
                "{body}"
            );
        }

        // 双 detail 键顺序：后出现的非 null 对象完整替换前一个对象，不残留旧值。
        let p = RouteRequestLogProbe::detached_test_probe();
        let mut projector = RequestLogMetadataProjector::default();
        projector
            .observe(
                br#"{"usage":{"input_tokens":10,"input_tokens_details":{"cached_tokens":4,"cache_write_tokens":2},"input_tokens_details":{"cached_tokens":1}}}"#,
                &p,
                Instant::now(),
            )
            .unwrap();
        let u = p.token_usage_for_test();
        assert_eq!(u.cached_input_tokens, Some(1));
        assert_eq!(u.cache_creation_input_tokens, None);
    }

    #[test]
    fn surrogate_pairs_and_lone_surrogates_follow_rfc8259() {
        let good = br#"{"model":"emoji-\uD83D\uDE00-\u00e9","type":"response.completed","response":{"usage":{"input_tokens":2,"output_tokens":1}}}"#;
        let probe = RouteRequestLogProbe::detached_test_probe();
        let mut p = RequestLogMetadataProjector::default();
        for chunk in good.chunks(3) {
            p.observe(chunk, &probe, Instant::now()).unwrap();
        }
        assert_eq!(
            probe.upstream_response_model_for_test().as_deref(),
            Some("emoji-\u{1F600}-é")
        );

        for bad in [
            br#"{"model":"\uD83D"}"#.as_slice(),
            br#"{"model":"\uDE00"}"#,
            br#"{"model":"\uD83D\u0041"}"#,
            br#"{"model":"\uZZZZ"}"#,
        ] {
            let probe = RouteRequestLogProbe::detached_test_probe();
            let mut p = RequestLogMetadataProjector::default();
            assert!(p.observe(bad, &probe, Instant::now()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn sse_projection_is_invariant_to_every_two_way_split_and_jitter_splits() {
        let mut wire = Vec::new();
        wire.extend_from_slice(
            b"\xef\xbb\xbf: keepalive comment\r\nevent: response.output_text.delta\n",
        );
        wire.extend_from_slice(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"你好\\\"中😀\\n\\\\\"}\r\n\r\n".as_bytes(),
        );
        wire.extend_from_slice(
            b"id: 1\nretry: 1000\ndata: {\"type\":\"response.reasoning_text.delta\",\"delta\":\"abcd\"}\n\n",
        );
        wire.extend_from_slice(
            "data:   {\"type\":\"response.completed\",\"response\":{\"model\":\"vendor\\u002fmodel\",\"service_tier\":\"priority\",\"status\":\"completed\",\"error\":{\"code\":\"none_code\",\"type\":\"x\"},\"usage\":{\"input_tokens\":120,\"output_tokens\":34,\"input_tokens_details\":{\"cached_tokens\":50,\"cache_write_tokens\":7},\"output_tokens_details\":{\"reasoning_tokens\":9}}}}\n\n".as_bytes(),
        );
        wire.extend_from_slice(
            b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"tail-unclosed",
        );

        let snapshot = |probe: &RouteRequestLogProbe| {
            (
                probe.token_usage_for_test(),
                probe.service_tier_for_test(),
                probe.upstream_response_model_for_test(),
                probe.projected_metadata_for_test(),
            )
        };
        let run = |chunks: &mut dyn Iterator<Item = &[u8]>| {
            let probe = RouteRequestLogProbe::detached_test_probe();
            let mut tap = RequestLogResponseTap::new(probe.clone());
            for chunk in chunks {
                tap.observe(&Bytes::copy_from_slice(chunk));
            }
            tap.finish();
            snapshot(&probe)
        };

        let expected = run(&mut std::iter::once(wire.as_slice()));
        let one_by_one: Vec<&[u8]> = wire.chunks(1).collect();
        assert_eq!(run(&mut one_by_one.into_iter()), expected);
        for split in 0..=wire.len() {
            let chunks = [&wire[..split] as &[u8], &wire[split..]];
            assert_eq!(
                run(&mut chunks.into_iter()),
                expected,
                "two-way split at byte {split} diverged"
            );
        }

        let mut rng = 0x9e37_79b9_7f4a_7c15_u64;
        for _ in 0..300 {
            let mut cuts = Vec::new();
            loop {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                let next = cuts.last().copied().unwrap_or(0) + (rng as usize % 37) + 1;
                if next >= wire.len() {
                    break;
                }
                cuts.push(next);
            }
            let mut chunks: Vec<&[u8]> = Vec::new();
            let mut start = 0;
            for cut in cuts {
                chunks.push(&wire[start..cut]);
                start = cut;
            }
            chunks.push(&wire[start..]);
            assert_eq!(run(&mut chunks.into_iter()), expected);
        }
    }

    #[test]
    fn projector_random_byte_mutations_never_panic_or_exceed_memory_bounds() {
        let seeds: Vec<Vec<u8>> = vec![
            br#"data: {"type":"response.completed","response":{"model":"a\"b\\c\u00e9\uD83D\uDE00","usage":{"input_tokens":9223372036854775807,"output_tokens":1,"input_tokens_details":{"cached_tokens":2}},"error":{"code":"rate","type":"quota"}}}"#.to_vec(),
            br#"{"message":{"usage":{"prompt_tokens":12,"completion_tokens":4},"model":"m"},"status":"incomplete","code":"c"}"#.to_vec(),
            br#"{"usage":{"input_tokens":1e3,"output_tokens":true,"total_tokens":null}}"#.to_vec(),
        ];
        std::thread::scope(|scope| {
            for worker in 0..4_u64 {
                let seeds = &seeds;
                scope.spawn(move || {
                    let mut rng = 0x1234_5678_9abc_def0_u64 ^ (worker.wrapping_mul(0x9e37_79b9));
                    let mut next_rand = || {
                        rng ^= rng << 13;
                        rng ^= rng >> 7;
                        rng ^= rng << 17;
                        rng
                    };
                    for _ in 0..2_500 {
                        let mut data = seeds[(next_rand() as usize) % seeds.len()].clone();
                        for _ in 0..(next_rand() % 8 + 1) {
                            let pos = (next_rand() as usize) % (data.len() + 1);
                            match next_rand() % 4 {
                                0 if pos < data.len() => data[pos] = (next_rand() & 0xff) as u8,
                                1 => data.insert(pos, (next_rand() & 0xff) as u8),
                                2 if pos < data.len() => {
                                    data.remove(pos);
                                }
                                _ => data.truncate(pos),
                            }
                        }
                        let probe = RouteRequestLogProbe::detached_test_probe();
                        let mut p = RequestLogMetadataProjector::default();
                        let mut offset = 0;
                        while offset < data.len() {
                            let len = ((next_rand() % 64) + 1) as usize;
                            let end = (offset + len).min(data.len());
                            let _ = p.observe(&data[offset..end], &probe, Instant::now());
                            assert!(p.string.len() <= REQUEST_LOG_METADATA_STRING_BYTES);
                            assert!(p.stack.len() <= REQUEST_LOG_USAGE_NESTING_DEPTH);
                            assert!(p.arena.len() <= ARENA_COMPACT_BYTES * 2);
                            offset = end;
                        }
                    }
                });
            }
        });
    }

    #[test]
    fn repeated_string_flood_stays_bounded_in_arena_memory() {
        let mut frame = String::from("{\"model\":\"first\"");
        for i in 0..20_000 {
            frame.push_str(&format!(
                ",\"model\":\"{}\",\"junk\":\"{}\",\"status\":\"s{i}\"",
                "m".repeat(200),
                "x".repeat(200)
            ));
        }
        frame.push('}');
        assert!(frame.len() > 10_000_000 / 2);
        let probe = RouteRequestLogProbe::detached_test_probe();
        let mut p = RequestLogMetadataProjector::default();
        for chunk in frame.as_bytes().chunks(4096) {
            p.observe(chunk, &probe, Instant::now()).unwrap();
            assert!(
                p.arena.len() <= ARENA_COMPACT_BYTES + 4096,
                "arena grew to {}",
                p.arena.len()
            );
        }
        assert_eq!(
            probe.upstream_response_model_for_test().as_deref(),
            Some("m".repeat(200).as_str())
        );
    }
}

#[cfg(test)]
mod perf_bench {
    use super::*;
    use std::time::{Duration, Instant};

    fn median(mut values: Vec<f64>) -> f64 {
        values.sort_by(f64::total_cmp);
        values[values.len() / 2]
    }

    fn completed_wire() -> Vec<u8> {
        let long_text =
            "流式输出 token with \"quoted\" path C:\\tmp\\a\n第二行中文与 emoji 🚀🧪 ".repeat(260);
        let args_json =
            serde_json::to_string(&"grep -n \"fn main\" src/*.rs\n中文路径\n".repeat(90)).unwrap();
        format!(
            "data: {{\"type\":\"response.completed\",\"response\":{{\"model\":\"gpt-5.1-codex\",\"service_tier\":\"default\",\"status\":\"completed\",\"output\":[{{\"type\":\"function_call\",\"arguments\":{args_json}}},{{\"type\":\"message\",\"content\":[{{\"type\":\"output_text\",\"text\":{}}}]}}],\"usage\":{{\"input_tokens\":12000,\"output_tokens\":3456,\"total_tokens\":15456,\"input_tokens_details\":{{\"cached_tokens\":8000}},\"output_tokens_details\":{{\"reasoning_tokens\":512}}}}}}}}\n\n",
            serde_json::to_string(&long_text).unwrap()
        )
        .into_bytes()
    }

    fn delta_wire(frames: usize) -> Vec<u8> {
        let mut wire = Vec::new();
        for i in 0..frames {
            let delta = format!("token-{i} 输出片段 alpha beta gamma \"ok\"\n");
            wire.extend_from_slice(
                format!(
                    "data: {{\"type\":\"response.output_text.delta\",\"delta\":{}}}\n\n",
                    serde_json::to_string(&delta).unwrap()
                )
                .as_bytes(),
            );
        }
        wire
    }

    #[test]
    #[ignore = "opt-in request log projector benchmark"]
    fn projector_hot_path_benchmark() {
        let wire = completed_wire();
        let rounds = 300;
        let mut samples = Vec::new();
        for _ in 0..15 {
            let probes: Vec<_> = (0..rounds)
                .map(|_| RouteRequestLogProbe::detached_test_probe())
                .collect();
            let start = Instant::now();
            for (round, probe) in probes.iter().enumerate() {
                let mut reader = RequestLogMetadataProjector::default();
                let mut offset = 0;
                let slice_seed = round % 97;
                while offset < wire.len() {
                    let step = 97 + ((offset + slice_seed) % 401);
                    let end = (offset + step).min(wire.len());
                    reader
                        .observe(&wire[offset..end], probe, Instant::now())
                        .unwrap();
                    offset = end;
                }
            }
            for probe in &probes {
                assert_eq!(probe.token_usage_for_test().total_tokens, Some(15_456));
            }
            samples.push(start.elapsed().as_secs_f64() * 1e6 / rounds as f64);
        }
        eprintln!(
            "AB_BENCH case=completed_sliced median_us={:.3}",
            median(samples)
        );

        let mut whole_samples = Vec::new();
        for _ in 0..20 {
            let probes: Vec<_> = (0..1000)
                .map(|_| RouteRequestLogProbe::detached_test_probe())
                .collect();
            let start = Instant::now();
            for probe in &probes {
                let mut reader = RequestLogMetadataProjector::default();
                reader.observe(&wire, probe, Instant::now()).unwrap();
            }
            for probe in &probes {
                assert_eq!(probe.token_usage_for_test().total_tokens, Some(15_456));
            }
            whole_samples.push(start.elapsed().as_secs_f64() * 1e6 / 1000.0);
        }
        eprintln!(
            "AB_BENCH case=completed_whole median_us={:.3}",
            median(whole_samples)
        );

        let delta_wire = delta_wire(5_000);
        let mut delta_samples = Vec::new();
        for _ in 0..20 {
            let probe = RouteRequestLogProbe::detached_test_probe();
            let mut reader = RequestLogMetadataProjector::default();
            let start = Instant::now();
            for chunk in delta_wire.chunks(4096) {
                reader.observe(chunk, &probe, Instant::now()).unwrap();
            }
            delta_samples.push(start.elapsed().as_secs_f64() * 1e3);
        }
        let delta_ms = median(delta_samples);
        eprintln!(
            "AB_BENCH case=delta_5000_frames bytes={} median_ms={:.3} ns_per_frame={:.1} throughput_mb_s={:.1}",
            delta_wire.len(),
            delta_ms,
            delta_ms * 1e6 / 5000.0,
            (delta_wire.len() as f64 / (1024.0 * 1024.0)) / (delta_ms / 1e3)
        );

        let cases = [
            (
                "observe_completed_ns",
                r#"{"type":"response.completed","response":{"status":"completed","model":"gpt-5.1-codex","service_tier":"default","usage":{"input_tokens":12000,"output_tokens":3456,"total_tokens":15456,"input_tokens_details":{"cached_tokens":8000},"output_tokens_details":{"reasoning_tokens":512}}}}"#,
            ),
            (
                "observe_delta_ns",
                r#"{"type":"response.output_text.delta","delta":"token 输出片段 alpha beta","item_id":"item_1","output_index":0}"#,
            ),
            (
                "observe_created_ns",
                r#"{"type":"response.created","response":{"status":"in_progress","model":"gpt-5.1-codex","service_tier":"default"}}"#,
            ),
        ];
        for (name, body) in cases {
            let value: Value = serde_json::from_str(body).unwrap();
            let probe = RouteRequestLogProbe::detached_test_probe();
            let mut ns = Vec::new();
            for _ in 0..20 {
                let start = Instant::now();
                for _ in 0..200_000 {
                    probe.observe_event_at(std::hint::black_box(&value), Instant::now());
                }
                ns.push(start.elapsed().as_secs_f64() * 1e9 / 200_000.0);
            }
            eprintln!("AB_BENCH case={name} median_ns={:.1}", median(ns));
        }
        let _ = Duration::from_secs(1);
    }
}
