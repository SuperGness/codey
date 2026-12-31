//! 日志查询、统计与文件清理；查询连接保持只读并兼容历史 schema。

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Context;
use rusqlite::{
    Connection, OpenFlags, params_from_iter,
    types::{Value as SqlValue, ValueRef},
};

use super::{
    MAX_LOG_STRING_BYTES, NDJSON_FILE_NAME, RouteRequestLogAnalytics, RouteRequestLogClearResult,
    RouteRequestLogCursor, RouteRequestLogDailyTrend, RouteRequestLogGroup, RouteRequestLogGroupBy,
    RouteRequestLogGroupSort, RouteRequestLogModelPage, RouteRequestLogModelQuery,
    RouteRequestLogQuery, RouteRequestLogQueryItem, RouteRequestLogQueryPage,
    RouteRequestLogSummary, RouteRequestLogTrend, SQLITE_BUSY_TIMEOUT, SQLITE_FILE_NAME,
    SessionGenerationTotals, to_i64, unix_timestamp_ms,
};
use crate::config::RouteRequestLogBackend;
use crate::sqlite_util::table_columns;

const DEFAULT_QUERY_PAGE_SIZE: u64 = 25;
const MAX_QUERY_PAGE: u64 = 1_000_000;
const MAX_QUERY_PAGE_SIZE: u64 = 100;
const MAX_QUERY_SEARCH_BYTES: usize = 256;
const MAX_QUERY_FILTER_BYTES: usize = 128;
const DAY_MS: u64 = 86_400_000;

/// 只接受配置或路由快照提供的别名，不能按斜杠猜测模型来源。
#[derive(Default)]
pub(crate) struct RouteRequestLogModelAliases {
    sources: HashMap<String, String>,
}

impl RouteRequestLogModelAliases {
    pub(crate) fn new(
        current_aliases: impl IntoIterator<Item = (String, String)>,
        raw_models: impl IntoIterator<Item = String>,
        historical_aliases: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        let raw_models = raw_models
            .into_iter()
            .map(|model| crate::model_id::key(&model))
            .collect::<HashSet<_>>();
        let mut sources = historical_aliases
            .into_iter()
            .filter(|(alias, source)| {
                !alias.trim().is_empty()
                    && !source.trim().is_empty()
                    && !raw_models.contains(&crate::model_id::key(alias))
            })
            .map(|(alias, source)| (crate::model_id::key(&alias), source.trim().to_owned()))
            .collect::<HashMap<_, _>>();
        // 与路由选择一致：当前别名优先，其次是原始模型，最后才是历史别名。
        sources.extend(current_aliases.into_iter().filter_map(|(alias, source)| {
            (!alias.trim().is_empty() && !source.trim().is_empty())
                .then(|| (crate::model_id::key(&alias), source.trim().to_owned()))
        }));
        Self { sources }
    }

    /// 实际上游模型与请求选择器不同时保留上游原值，不再次解别名。
    fn resolve<'a>(&'a self, model: Option<&'a str>, requested_model: &'a str) -> &'a str {
        let selector = model.unwrap_or(requested_model);
        if self.sources.is_empty() || !crate::model_id::equal(selector, requested_model) {
            return selector;
        }
        let key = selector.trim();
        let source = if key.bytes().any(|byte| byte.is_ascii_uppercase()) {
            self.sources.get(&key.to_ascii_lowercase())
        } else {
            self.sources.get(key)
        };
        source.map_or(selector, String::as_str)
    }
}

/// 只对计时合法、输出与生成时长都达到下限的请求返回 `$then`，否则为 NULL。
/// 上游首字节时间以发送上游请求为起点，先加路由前置耗时，再从请求总耗时扣除。
/// 分步减法及非负校验避免非法历史计时与整数加法溢出。
macro_rules! qualified_generation_case {
    ($then:literal) => {
        concat!(
            "CASE
        WHEN total_duration_ms >= 0
            AND router_pre_upstream_ms >= 0
            AND upstream_first_byte_ms >= 0
            AND router_pre_upstream_ms <= total_duration_ms
            AND upstream_first_byte_ms <= total_duration_ms - router_pre_upstream_ms
            AND output_tokens >= 100
            AND total_duration_ms - router_pre_upstream_ms - upstream_first_byte_ms >= 100
        THEN ",
            $then,
            " END"
        )
    };
}

/// 上游响应阶段每秒输出 Token 数，口径与写入侧的 `output_tokens_per_second` 一致。
const OUTPUT_SPEED_SQL: &str = qualified_generation_case!(
    "output_tokens * 1000.0 / (total_duration_ms - router_pre_upstream_ms - upstream_first_byte_ms)"
);
/// 汇总速度与单条速度口径一致，但按合格请求的输出总量除以生成总时长，
/// 逐条取平均会被短请求带偏。
#[cfg(test)]
const OUTPUT_SPEED_SUM_SQL: &str = concat!(
    "SUM(",
    qualified_generation_case!("output_tokens"),
    ") * 1000.0 / SUM(",
    qualified_generation_case!(
        "total_duration_ms - router_pre_upstream_ms - upstream_first_byte_ms"
    ),
    ")"
);

impl Default for RouteRequestLogQuery {
    fn default() -> Self {
        Self {
            page: 1,
            page_size: DEFAULT_QUERY_PAGE_SIZE,
            search: None,
            provider: None,
            model: None,
            status: None,
            protocol: None,
            from_unix_ms: None,
            to_unix_ms: None,
            cursor_mode: false,
            cursor: None,
            request_id: None,
            request_kind: None,
            session_id: None,
            official_account_id: None,
            group_by: None,
            all_time: false,
            group_sort: None,
            include_daily_trend: false,
        }
    }
}

impl RouteRequestLogQuery {
    fn normalize(mut self) -> anyhow::Result<Self> {
        if self.page == 0 || self.page > MAX_QUERY_PAGE {
            anyhow::bail!("page（页码）必须在 1 到 {MAX_QUERY_PAGE} 之间");
        }
        if self.page_size == 0 || self.page_size > MAX_QUERY_PAGE_SIZE {
            anyhow::bail!("pageSize（每页条数）必须在 1 到 {MAX_QUERY_PAGE_SIZE} 之间");
        }
        normalize_query_value(
            &mut self.search,
            MAX_QUERY_SEARCH_BYTES,
            "search（搜索内容）",
        )?;
        normalize_query_value(
            &mut self.provider,
            MAX_QUERY_FILTER_BYTES,
            "provider（供应商）",
        )?;
        normalize_query_value(&mut self.model, MAX_LOG_STRING_BYTES, "model（模型）")?;
        normalize_query_value(
            &mut self.request_id,
            MAX_LOG_STRING_BYTES,
            "requestId（请求 ID）",
        )?;
        normalize_query_value(
            &mut self.request_kind,
            MAX_QUERY_FILTER_BYTES,
            "requestKind（请求类型）",
        )?;
        normalize_query_value(
            &mut self.session_id,
            MAX_LOG_STRING_BYTES,
            "sessionId（会话 ID）",
        )?;
        normalize_query_value(
            &mut self.official_account_id,
            MAX_LOG_STRING_BYTES,
            "officialAccountId（官方账号）",
        )?;
        if self.cursor_mode || self.from_unix_ms.is_some() || self.to_unix_ms.is_some() {
            let to = self.to_unix_ms.unwrap_or_else(unix_timestamp_ms);
            let from = self
                .from_unix_ms
                .unwrap_or_else(|| to.saturating_sub(DAY_MS));
            if from >= to || to > i64::MAX as u64 || to - from > 366 * DAY_MS {
                anyhow::bail!(
                    "fromUnixMs 必须小于 toUnixMs，且时间范围不能超过 366 天（toUnixMs 不能超过 i64::MAX）"
                );
            }
            self.from_unix_ms = Some(from);
            self.to_unix_ms = Some(to);
        }
        if let Some(cursor) = &self.cursor
            && (!self.cursor_mode
                || cursor.timestamp_unix_ms > i64::MAX as u64
                || cursor.request_id.is_empty()
                || cursor.request_id.len() > MAX_LOG_STRING_BYTES)
        {
            anyhow::bail!(
                "cursor（分页游标）无效：仅在 cursorMode 为 true 时可用，且 requestId 非空、timestampUnixMs 合法"
            );
        }
        Ok(self)
    }
}

fn check_list_options(query: &RouteRequestLogQuery) -> anyhow::Result<()> {
    if query.all_time || query.group_sort.is_some() || query.include_daily_trend {
        anyhow::bail!(
            "allTime、groupSort、includeDailyTrend 仅适用于用量统计接口 query_route_request_log_stats"
        );
    }
    Ok(())
}

fn check_stats_options(query: &RouteRequestLogQuery) -> anyhow::Result<()> {
    if query.all_time
        && (query.from_unix_ms.is_some()
            || query.to_unix_ms.is_some()
            || query.cursor_mode
            || query.cursor.is_some())
    {
        anyhow::bail!("allTime 为 true 时不能同时指定 fromUnixMs、toUnixMs 或 cursor/cursorMode");
    }
    Ok(())
}

fn normalize_list_query(query: RouteRequestLogQuery) -> anyhow::Result<RouteRequestLogQuery> {
    check_list_options(&query)?;
    query.normalize()
}

fn normalize_stats_query(mut query: RouteRequestLogQuery) -> anyhow::Result<RouteRequestLogQuery> {
    check_stats_options(&query)?;
    query.cursor_mode = !query.all_time;
    query.cursor = None;
    query.normalize()
}

fn normalize_model_query(
    query: &RouteRequestLogModelQuery,
) -> anyhow::Result<RouteRequestLogQuery> {
    anyhow::ensure!(
        query
            .after_model
            .as_ref()
            .is_none_or(|value| value.len() <= 4096),
        "afterModel（模型游标）长度不能超过 4096 字节"
    );
    RouteRequestLogQuery {
        from_unix_ms: query.from_unix_ms,
        to_unix_ms: query.to_unix_ms,
        provider: query.provider.clone(),
        official_account_id: query.official_account_id.clone(),
        cursor_mode: true,
        ..Default::default()
    }
    .normalize()
}

/// HTTP 入口在解析 JSON 后立即调用，使非法参数返回 400 与具体字段原因，而不是进入后台任务后报 500。
pub(crate) fn validate_route_request_log_query(
    query: &RouteRequestLogQuery,
    statistics: bool,
) -> Result<(), String> {
    let result = if statistics {
        normalize_stats_query(query.clone())
    } else {
        normalize_list_query(query.clone())
    };
    result.map(|_| ()).map_err(|error| format!("{error:#}"))
}

pub(crate) fn validate_route_request_log_model_query(
    query: &RouteRequestLogModelQuery,
) -> Result<(), String> {
    normalize_model_query(query)
        .map(|_| ())
        .map_err(|error| format!("{error:#}"))
}

fn append_runtime_history_boundary(
    sql: &mut String,
    values: &mut Vec<SqlValue>,
    boundary: Option<&crate::conversation_stats::RuntimeHistoryBoundary>,
) {
    if let Some(boundary) = boundary {
        if boundary.exclude_entire_millisecond {
            sql.push_str(" AND timestamp_unix_ms < ?");
            values.push(SqlValue::Integer(to_i64(boundary.timestamp_unix_ms)));
        } else {
            // 显式上界供会话时间索引使用；仅边界同毫秒需要额外排除少量 ID。
            sql.push_str(" AND timestamp_unix_ms <= ?");
            values.push(SqlValue::Integer(to_i64(boundary.timestamp_unix_ms)));
            if !boundary.request_ids.is_empty() {
                sql.push_str(" AND (timestamp_unix_ms < ? OR request_id NOT IN (");
                values.push(SqlValue::Integer(to_i64(boundary.timestamp_unix_ms)));
                for (index, id) in boundary.request_ids.iter().enumerate() {
                    if index > 0 {
                        sql.push(',');
                    }
                    sql.push('?');
                    values.push(SqlValue::Text(id.clone()));
                }
                sql.push_str("))");
            }
        }
    }
}

fn log_file_size(path: &Path) -> anyhow::Result<Option<u64>> {
    match fs::metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(meta.len())),
        Ok(_) => anyhow::bail!("请求日志路径不是普通文件，{}", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => {
            Err(error).with_context(|| format!("无法读取请求日志文件属性，{}", path.display()))
        }
    }
}

/// 最近一轮只查询明确时间窗，沿用会话时间索引，不扫描其他会话或旧轮次。
pub(crate) fn last_turn_recorded_stats(
    root: &Path,
    session_id: &str,
    window: &crate::conversation_stats::TurnWindow,
    boundary: Option<&crate::conversation_stats::RuntimeHistoryBoundary>,
) -> anyhow::Result<Option<crate::conversation_stats::TurnRequestTotals>> {
    let path = root.join(SQLITE_FILE_NAME);
    if log_file_size(&path)?.is_none() {
        return Ok(None);
    }
    let connection = open_query_connection(&path)?;
    let (sql, values) = last_turn_stats_query(session_id, window, boundary);
    let mut statement = match connection.prepare(&sql) {
        Ok(statement) => statement,
        Err(error) => {
            // 旧版本没有会话时间索引或计时列。保留按会话查询的边界，避免退化为全表扫描。
            let columns = table_columns(&connection, "route_request_logs")?;
            let indexed: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='idx_route_request_logs_session_time' AND type='index')",
                [], |row| row.get(0))?;
            if !indexed
                || ![
                    "codex_session_id",
                    "codex_session_is_parent",
                    "timestamp_unix_ms",
                    "request_kind",
                    "total_duration_ms",
                    "router_pre_upstream_ms",
                    "upstream_first_byte_ms",
                    "downstream_first_content_ms",
                    "output_tokens",
                ]
                .iter()
                .all(|key| columns.contains(*key))
            {
                return Ok(None);
            }
            return Err(error.into());
        }
    };
    let totals = statement.query_row(params_from_iter(values), |row| {
        Ok(crate::conversation_stats::TurnRequestTotals {
            requests: row.get(0)?,
            model_duration_ms: row.get::<_, Option<u64>>(1)?.unwrap_or(0),
            model_samples: row.get(2)?,
            ttft_total_ms: row.get::<_, Option<f64>>(3)?.unwrap_or(0.0),
            ttft_samples: row.get(4)?,
            generation: SessionGenerationTotals {
                output_tokens: row.get::<_, Option<f64>>(5)?.unwrap_or(0.0),
                generation_ms: row.get::<_, Option<f64>>(6)?.unwrap_or(0.0),
                requests: row.get(7)?,
            },
            excluded_boundary_requests: row.get(8)?,
        })
    })?;
    Ok((totals.requests > 0 || totals.excluded_boundary_requests > 0).then_some(totals))
}

fn last_turn_stats_query(
    session_id: &str,
    window: &crate::conversation_stats::TurnWindow,
    boundary: Option<&crate::conversation_stats::RuntimeHistoryBoundary>,
) -> (String, Vec<SqlValue>) {
    let generation = "output_tokens >= 0 AND router_pre_upstream_ms >= 0 AND upstream_first_byte_ms >= 0 AND total_duration_ms >= router_pre_upstream_ms AND total_duration_ms - router_pre_upstream_ms > upstream_first_byte_ms";
    let model = "router_pre_upstream_ms >= 0 AND total_duration_ms >= router_pre_upstream_ms";
    let ttft =
        "downstream_first_content_ms >= 0 AND downstream_first_content_ms <= total_duration_ms";
    let mut sql = format!("SELECT COUNT(CASE WHEN inside_turn = 1 THEN 1 END),
        SUM(CASE WHEN {model} THEN total_duration_ms - router_pre_upstream_ms END),
        COUNT(CASE WHEN {model} THEN 1 END),
        SUM(CASE WHEN {ttft} THEN downstream_first_content_ms * 1.0 END),
        COUNT(CASE WHEN {ttft} THEN 1 END),
        SUM(CASE WHEN {generation} THEN output_tokens * 1.0 END),
        SUM(CASE WHEN {generation} THEN (total_duration_ms - router_pre_upstream_ms - upstream_first_byte_ms) * 1.0 END),
        COUNT(CASE WHEN {generation} THEN 1 END),
        COUNT(CASE WHEN inside_turn = 0 THEN 1 END)
        FROM (SELECT total_duration_ms, router_pre_upstream_ms, downstream_first_content_ms,
            upstream_first_byte_ms, output_tokens, 1 AS inside_turn
        FROM route_request_logs INDEXED BY idx_route_request_logs_session_time
        WHERE codex_session_id IN (?, ?) AND request_kind = 'responses'
        AND COALESCE(codex_session_is_parent, 0) = 0 AND timestamp_unix_ms > ?");
    let mut values = vec![
        SqlValue::Text(session_id.to_owned()),
        SqlValue::Text(format!("local:{session_id}")),
        SqlValue::Integer(to_i64(window.started_at_unix_ms)),
    ];
    if let Some(end) = window.completed_at_unix_ms {
        sql.push_str(" AND timestamp_unix_ms < ?");
        values.push(SqlValue::Integer(to_i64(end)));
    }
    append_runtime_history_boundary(&mut sql, &mut values, boundary);
    // 起止毫秒内没有 turn ID 的请求无法可靠归属。单独精确查这两个毫秒，
    // 不扩大上述历史范围，也不漏掉运行期去重上界之后的结束边界样本。
    sql.push_str(
        " UNION ALL SELECT NULL, NULL, NULL, NULL, NULL, 0
        FROM route_request_logs INDEXED BY idx_route_request_logs_session_time
        WHERE codex_session_id IN (?, ?) AND request_kind = 'responses'
        AND COALESCE(codex_session_is_parent, 0) = 0 AND timestamp_unix_ms IN (?",
    );
    values.extend([
        SqlValue::Text(session_id.to_owned()),
        SqlValue::Text(format!("local:{session_id}")),
        SqlValue::Integer(to_i64(window.started_at_unix_ms)),
    ]);
    if let Some(end) = window.completed_at_unix_ms {
        sql.push_str(", ?");
        values.push(SqlValue::Integer(to_i64(end)));
    }
    sql.push_str("))");
    (sql, values)
}

pub(crate) fn query_route_request_logs(
    root: &Path,
    backend: RouteRequestLogBackend,
    query: RouteRequestLogQuery,
) -> anyhow::Result<RouteRequestLogQueryPage> {
    let query = normalize_list_query(query)?;
    if backend == RouteRequestLogBackend::Ndjson {
        return Ok(RouteRequestLogQueryPage {
            status: "unavailable",
            backend: "ndjson",
            queryable: false,
            reason: Some("ndjson_not_queryable"),
            page: query.page,
            page_size: query.page_size,
            total: 0,
            total_pages: 0,
            items: Vec::new(),
            next_cursor: None,
            has_more: false,
        });
    }

    let path = root.join(SQLITE_FILE_NAME);
    if log_file_size(&path)?.is_none() {
        return Ok(empty_query_page(query.page, query.page_size));
    }
    query_sqlite_route_request_logs(&path, &query)
}

fn query_sqlite_route_request_logs(
    path: &Path,
    query: &RouteRequestLogQuery,
) -> anyhow::Result<RouteRequestLogQueryPage> {
    let mut connection = open_query_connection(path)?;
    let transaction = connection.transaction()?;
    let optional_columns = sqlite_optional_columns(&transaction)?;
    if query.official_account_id.is_some() && !optional_columns.official_account {
        return Ok(empty_query_page(query.page, query.page_size));
    }
    let (mut where_clause, mut filter_params) =
        sqlite_query_filters(query, optional_columns.official_account);
    // Legacy page-number callers still receive a precise count. The UI uses cursors.
    let total = if query.cursor_mode {
        0
    } else {
        transaction.query_row(
            &format!("SELECT COUNT(*) FROM route_request_logs{where_clause}"),
            params_from_iter(filter_params.iter()),
            |row| row_u64(row, 0),
        )?
    };
    let total_pages = total.div_ceil(query.page_size);
    let offset = query.page.saturating_sub(1).saturating_mul(query.page_size);
    if let Some(cursor) = &query.cursor {
        where_clause.push_str(" AND (timestamp_unix_ms, request_id) < (?, ?)");
        filter_params.push(SqlValue::Integer(to_i64(cursor.timestamp_unix_ms)));
        filter_params.push(SqlValue::Text(cursor.request_id.clone()));
    }
    let pagination = if query.cursor_mode {
        "LIMIT ?"
    } else {
        "LIMIT ? OFFSET ?"
    };
    let tier_columns = if optional_columns.tiers {
        "requested_service_tier, service_tier"
    } else {
        "NULL, NULL"
    };
    let account_column = if optional_columns.official_account {
        "official_account_id"
    } else {
        "NULL"
    };
    let request_shape_columns = if optional_columns.request_shape {
        "request_input_state, request_input_items, request_has_previous_response_id,
            request_bytes, upstream_input_state, upstream_input_items,
            upstream_has_previous_response_id, upstream_bytes"
    } else {
        "NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL"
    };
    let response_header_column = if optional_columns.response_headers {
        "upstream_response_headers"
    } else {
        "NULL"
    };
    let response_model_column = if optional_columns.response_model {
        "upstream_response_model"
    } else {
        "NULL"
    };
    let concurrency_wait_column = if optional_columns.concurrency_wait {
        "concurrency_wait_ms"
    } else {
        "NULL"
    };
    let select_sql = format!(
        "SELECT
            request_id, trace_id, timestamp_unix_ms, provider, provider_name,
            requested_model, model, reasoning_effort, thinking_budget_tokens,
            ttft_ms, router_pre_upstream_ms, upstream_first_byte_ms,
            downstream_first_content_ms, upstream_header_ms, total_duration_ms, queue_delay_ms,
            input_tokens, output_tokens, cached_input_tokens,
            cache_creation_input_tokens, reasoning_output_tokens, total_tokens,
            usage_reported, usage_unavailable_reason, request_protocol,
            upstream_transport, request_kind, status, status_code,
            upstream_status_code, error_code, completion_reason, fallback_count,
            fallback_reason, upstream_authority,
            upstream_request_id, upstream_protocol, protocol_bridge,
            first_byte_source, subagent, upstream_error_summary,
            codex_session_id, codex_session_is_parent, {tier_columns},
            upstream_request_headers, {account_column}, {request_shape_columns},
            {response_header_column}, {response_model_column},
            {OUTPUT_SPEED_SQL} AS output_tokens_per_second, {concurrency_wait_column},
            {diagnostic_columns}
         FROM route_request_logs{where_clause}
         ORDER BY timestamp_unix_ms DESC, request_id DESC
         {pagination}",
        diagnostic_columns = if optional_columns.diagnostics {
            "route_decision, upstream_attempts, attempts_omitted"
        } else {
            "NULL, NULL, NULL"
        }
    );
    let mut page_params = filter_params;
    page_params.push(SqlValue::Integer(to_i64(
        query.page_size + u64::from(query.cursor_mode),
    )));
    if !query.cursor_mode {
        page_params.push(SqlValue::Integer(to_i64(offset)));
    }
    let mut statement = transaction.prepare(&select_sql)?;
    let mut items = statement
        .query_map(params_from_iter(page_params), query_item_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    transaction.commit()?;
    let has_more = if query.cursor_mode {
        items.len() > query.page_size as usize
    } else {
        query.page < total_pages
    };
    items.truncate(query.page_size as usize);
    let next_cursor = if has_more {
        items.last().map(|item| RouteRequestLogCursor {
            timestamp_unix_ms: item.timestamp_unix_ms,
            request_id: item.request_id.clone(),
        })
    } else {
        None
    };

    Ok(RouteRequestLogQueryPage {
        status: "ok",
        backend: "sqlite",
        queryable: true,
        reason: None,
        page: query.page,
        page_size: query.page_size,
        total,
        total_pages,
        items,
        next_cursor,
        has_more,
    })
}

fn empty_query_page(page: u64, page_size: u64) -> RouteRequestLogQueryPage {
    RouteRequestLogQueryPage {
        status: "ok",
        backend: "sqlite",
        queryable: true,
        reason: None,
        page,
        page_size,
        total: 0,
        total_pages: 0,
        items: Vec::new(),
        next_cursor: None,
        has_more: false,
    }
}

/// `has_official_account_column` keeps unfiltered queries and search working
/// against a database the writer has not migrated yet; an explicit official
/// account filter matches no legacy rows.
fn sqlite_query_filters(
    query: &RouteRequestLogQuery,
    has_official_account_column: bool,
) -> (String, Vec<SqlValue>) {
    let mut clauses: Vec<String> = Vec::new();
    let mut values = Vec::new();
    if let (Some(from), Some(to)) = (query.from_unix_ms, query.to_unix_ms) {
        clauses.push("timestamp_unix_ms >= ? AND timestamp_unix_ms < ?".into());
        values.extend([
            SqlValue::Integer(to_i64(from)),
            SqlValue::Integer(to_i64(to)),
        ]);
    }
    for (column, value) in [
        ("request_id", &query.request_id),
        ("request_kind", &query.request_kind),
        ("codex_session_id", &query.session_id),
    ] {
        if let Some(value) = value {
            clauses.push(format!("{column} = ?"));
            values.push(SqlValue::Text(value.clone()));
        }
    }
    if let Some(search) = &query.search {
        let pattern = format!("%{}%", escape_like_pattern(search));
        let account_search = if has_official_account_column {
            "
              OR COALESCE(official_account_id, '') LIKE ? ESCAPE '\\'"
        } else {
            ""
        };
        let search_clause = format!(
            "(request_id LIKE ? ESCAPE '\\'
              OR trace_id LIKE ? ESCAPE '\\'
              OR COALESCE(provider, '') LIKE ? ESCAPE '\\'
              OR COALESCE(provider_name, '') LIKE ? ESCAPE '\\'
              OR requested_model LIKE ? ESCAPE '\\'
              OR COALESCE(model, '') LIKE ? ESCAPE '\\'
              OR COALESCE(error_code, '') LIKE ? ESCAPE '\\'
              OR COALESCE(upstream_request_id, '') LIKE ? ESCAPE '\\'
              OR COALESCE(upstream_error_summary, '') LIKE ? ESCAPE '\\'
              OR COALESCE(codex_session_id, '') LIKE ? ESCAPE '\\'{account_search})",
        );
        values.extend(
            (0..if has_official_account_column { 11 } else { 10 })
                .map(|_| SqlValue::Text(pattern.clone())),
        );
        clauses.push(search_clause);
    }
    if let Some(provider) = &query.provider {
        clauses.push("provider = ? COLLATE NOCASE".into());
        values.push(SqlValue::Text(provider.clone()));
    }
    if let Some(model) = &query.model {
        clauses.push("COALESCE(model, requested_model) = ? COLLATE NOCASE".into());
        values.push(SqlValue::Text(model.clone()));
    }
    if let Some(status) = &query.status {
        clauses.push("status = ?".into());
        values.push(SqlValue::Text(status.as_str().to_owned()));
    }
    if let Some(protocol) = &query.protocol {
        clauses.push("upstream_transport = ?".into());
        values.push(SqlValue::Text(protocol.as_str().to_owned()));
    }
    if let Some(account_id) = &query.official_account_id {
        if has_official_account_column {
            clauses.push("official_account_id = ?".into());
            values.push(SqlValue::Text(account_id.clone()));
        } else {
            clauses.push("1 = 0".into());
        }
    }
    if clauses.is_empty() {
        (String::new(), values)
    } else {
        (format!(" WHERE {}", clauses.join(" AND ")), values)
    }
}

#[cfg(test)]
fn summary_columns() -> String {
    format!(
        "COUNT(*),
    COALESCE(SUM(status = 'succeeded'), 0), COALESCE(SUM(status = 'failed'), 0),
    COALESCE(SUM(status = 'incomplete'), 0), COALESCE(SUM(status = 'cancelled'), 0),
    AVG(CASE WHEN total_duration_ms >= 0 THEN total_duration_ms END),
    AVG(CASE WHEN COALESCE(downstream_first_content_ms, ttft_ms) >= 0
        THEN COALESCE(downstream_first_content_ms, ttft_ms) END),
    {OUTPUT_SPEED_SUM_SQL},
    AVG(CASE WHEN router_pre_upstream_ms >= 0 THEN router_pre_upstream_ms END),
    AVG(CASE WHEN upstream_header_ms >= 0 THEN upstream_header_ms END),
    AVG(CASE WHEN upstream_first_byte_ms >= 0 THEN upstream_first_byte_ms END),
    AVG(CASE WHEN downstream_first_content_ms >= 0 THEN downstream_first_content_ms END),
    AVG(CASE WHEN queue_delay_ms >= 0 THEN queue_delay_ms END),
    SUM(input_tokens), SUM(output_tokens), SUM(total_tokens), SUM(cached_input_tokens),
    COALESCE(SUM(usage_reported != 0), 0), COUNT(total_tokens)"
    )
}

#[cfg(test)]
fn summary_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RouteRequestLogSummary> {
    let total = row_u64(row, 0)?;
    let succeeded_count = row_u64(row, 1)?;
    Ok(RouteRequestLogSummary {
        total,
        succeeded_count,
        failed_count: row_u64(row, 2)?,
        incomplete_count: row_u64(row, 3)?,
        cancelled_count: row_u64(row, 4)?,
        avg_duration: row.get(5)?,
        avg_ttft: row.get(6)?,
        avg_output_tokens_per_second: row.get(7)?,
        avg_router_pre_upstream: row.get(8)?,
        avg_upstream_header: row.get(9)?,
        avg_upstream_first_byte: row.get(10)?,
        avg_downstream_first_content: row.get(11)?,
        avg_queue_delay: row.get(12)?,
        success_rate: (total > 0).then_some(succeeded_count as f64 * 100.0 / total as f64),
        input_tokens_sum: row_optional_u64(row, 13)?,
        output_tokens_sum: row_optional_u64(row, 14)?,
        total_tokens_sum: row_optional_u64(row, 15)?,
        cached_tokens_sum: row_optional_u64(row, 16)?,
        usage_reported_count: row_u64(row, 17)?,
        total_tokens_known_count: row_u64(row, 18)?,
    })
}

fn optional_u64_from_i64(value: Option<i64>) -> Option<u64> {
    value.map(|value| u64::try_from(value).unwrap_or_default())
}

/// 单遍行扫描在栈上提取一次的统计输入，避免为每个聚合桶重复读取 SQLite 列。
struct StatRow<'a> {
    timestamp_ms: i64,
    status: &'a str,
    counts: [u64; 7],
    timings: [Option<i64>; 7],
    tokens: [Option<i64>; 6],
}

fn optional_text<'a>(row: &'a rusqlite::Row<'_>, index: usize) -> anyhow::Result<Option<&'a str>> {
    Ok(match row.get_ref(index)? {
        ValueRef::Text(bytes) => Some(std::str::from_utf8(bytes)?),
        _ => None,
    })
}

impl<'a> StatRow<'a> {
    fn read(row: &'a rusqlite::Row<'_>) -> anyhow::Result<Self> {
        // 列顺序见统计查询 SELECT 列表。
        let total_duration: Option<i64> = row.get(3)?;
        let downstream: Option<i64> = row.get(4)?;
        let ttft: Option<i64> = row.get(5)?;
        let pre: Option<i64> = row.get(6)?;
        let first_byte: Option<i64> = row.get(8)?;
        let status = optional_text(row, 1)?.unwrap_or("");
        let mut tokens = [
            row.get(10)?,
            row.get(11)?,
            row.get(12)?,
            row.get(13)?,
            None,
            None,
        ];
        if let (Some(total), Some(pre), Some(first_byte), Some(output)) =
            (total_duration, pre, first_byte, tokens[1])
            && pre >= 0
            && first_byte >= 0
            && pre <= total
            && output >= 100
            && total - pre - first_byte >= 100
        {
            tokens[4] = Some(output);
            tokens[5] = Some(total - pre - first_byte);
        }
        Ok(Self {
            timestamp_ms: row.get(0)?,
            status,
            counts: [
                1,
                u64::from(status == "succeeded"),
                u64::from(status == "failed"),
                u64::from(status == "incomplete"),
                u64::from(status == "cancelled"),
                u64::from(row.get::<_, i64>(2)? != 0),
                u64::from(tokens[2].is_some()),
            ],
            timings: [
                total_duration,
                downstream.or(ttft),
                pre,
                row.get(7)?,
                first_byte,
                downstream,
                row.get(9)?,
            ]
            .map(|timing| timing.filter(|&ms| ms >= 0)),
            tokens,
        })
    }

    fn bucket(&self, bucket_ms: i64) -> i64 {
        self.timestamp_ms / bucket_ms * bucket_ms
    }
}

fn add_tokens(sum: &mut Option<i64>, value: Option<i64>) -> anyhow::Result<()> {
    if let Some(value) = value {
        *sum = Some(
            sum.unwrap_or(0)
                .checked_add(value)
                .context("请求日志 token 统计值超出 SQLite 整数上限")?,
        );
    }
    Ok(())
}

#[derive(Default)]
struct StatisticsAggregate {
    counts: [u64; 7],
    timings: [(i128, u64); 7],
    token_sums: [Option<i64>; 6],
}

impl StatisticsAggregate {
    fn observe(&mut self, row: &StatRow<'_>) -> anyhow::Result<()> {
        for (sum, value) in self.counts.iter_mut().zip(row.counts) {
            *sum += value;
        }
        for (slot, value) in self.timings.iter_mut().zip(row.timings) {
            if let Some(value) = value {
                slot.0 += i128::from(value);
                slot.1 += 1;
            }
        }
        for (sum, value) in self.token_sums.iter_mut().zip(row.tokens) {
            add_tokens(sum, value)?;
        }
        Ok(())
    }

    fn summary(&self) -> RouteRequestLogSummary {
        let [
            total,
            succeeded_count,
            failed_count,
            incomplete_count,
            cancelled_count,
            usage_reported_count,
            total_tokens_known_count,
        ] = self.counts;
        let [
            avg_duration,
            avg_ttft,
            avg_router_pre_upstream,
            avg_upstream_header,
            avg_upstream_first_byte,
            avg_downstream_first_content,
            avg_queue_delay,
        ] = self
            .timings
            .map(|(sum, count)| (count > 0).then_some(sum as f64 / count as f64));
        let [
            input_tokens_sum,
            output_tokens_sum,
            total_tokens_sum,
            cached_tokens_sum,
            speed_tokens,
            speed_generation,
        ] = self.token_sums.map(optional_u64_from_i64);
        let avg_output_tokens_per_second =
            speed_tokens
                .zip(speed_generation)
                .and_then(|(tokens, generation)| {
                    (generation > 0).then_some(tokens as f64 * 1_000.0 / generation as f64)
                });
        RouteRequestLogSummary {
            total,
            succeeded_count,
            failed_count,
            incomplete_count,
            cancelled_count,
            avg_duration,
            avg_ttft,
            avg_router_pre_upstream,
            avg_upstream_header,
            avg_upstream_first_byte,
            avg_downstream_first_content,
            avg_queue_delay,
            avg_output_tokens_per_second,
            success_rate: (total > 0).then_some(succeeded_count as f64 * 100.0 / total as f64),
            input_tokens_sum,
            output_tokens_sum,
            total_tokens_sum,
            cached_tokens_sum,
            usage_reported_count,
            total_tokens_known_count,
        }
    }
}

#[derive(Default)]
struct DayAggregate {
    total: u64,
    total_tokens_sum: Option<i64>,
    total_tokens_known_count: u64,
}

pub(crate) fn query_route_request_log_models(
    root: &Path,
    backend: RouteRequestLogBackend,
    query: RouteRequestLogModelQuery,
) -> anyhow::Result<RouteRequestLogModelPage> {
    let after_model = query.after_model.clone();
    let query = normalize_model_query(&query)?;
    let mut result = RouteRequestLogModelPage {
        queryable: backend == RouteRequestLogBackend::Sqlite,
        models: Vec::new(),
        next_cursor: None,
    };
    let path = root.join(SQLITE_FILE_NAME);
    if !result.queryable || log_file_size(&path)?.is_none() {
        return Ok(result);
    }
    let mut connection = open_query_connection(&path)?;
    let transaction = connection.transaction()?;
    let account_filter = query.official_account_id.is_some();
    if account_filter && !sqlite_optional_columns(&transaction)?.official_account {
        return Ok(result);
    }
    const PAGE_SIZE: usize = 200;
    // 命中行数少时，遍历全库模型逐个核对时间范围的成本可能超过直接去重。
    const SEEK_THRESHOLD: usize = PAGE_SIZE * 3;
    let (mut filter, mut values) = sqlite_query_filters(&query, account_filter);
    // 旧库、渠道筛选和短时间范围走普通去重。其余查询直接跳到索引里的下一个模型，
    // 避免为少量高频模型读完全部历史记录。
    let seek = query.provider.is_none()
        && !account_filter
        && transaction.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name='idx_route_request_logs_model_cursor')
                AND EXISTS(SELECT 1 FROM route_request_logs{filter} LIMIT 1 OFFSET {SEEK_THRESHOLD})"),
            params_from_iter(values.iter()), |row| row.get::<_, bool>(0))?;
    let sql = if seek {
        values.insert(0, SqlValue::Text(after_model.unwrap_or_default()));
        // 先按名称跳到下一个模型，再用同一索引的第二列定位时间段。
        // 直接混用两个范围条件会从每个模型的最早一条记录扫到查询起点。
        format!(
            "WITH RECURSIVE names(model_key) AS (
                VALUES(?1)
                UNION ALL
                SELECT (SELECT COALESCE(model, requested_model)
                        FROM route_request_logs INDEXED BY idx_route_request_logs_model_cursor
                        WHERE COALESCE(model, requested_model) > names.model_key COLLATE BINARY
                        ORDER BY COALESCE(model, requested_model) LIMIT 1)
                FROM names WHERE model_key IS NOT NULL
             ), page AS MATERIALIZED (
                SELECT model_key FROM names
                WHERE model_key > ?1 AND TRIM(model_key) <> '' AND EXISTS (
                    SELECT 1 FROM route_request_logs INDEXED BY idx_route_request_logs_model_cursor
                    {filter} AND COALESCE(model, requested_model) = names.model_key COLLATE BINARY
                ) LIMIT {}
             )
             SELECT model_key FROM page ORDER BY model_key COLLATE BINARY",
            PAGE_SIZE + 1
        )
    } else {
        filter.push_str(" AND TRIM(COALESCE(model, requested_model)) <> ''");
        if let Some(after) = after_model {
            // SQLite 的一元 + 保留值，排除该表达式作为索引查找条件。
            // 后续页仍先按时间或线路筛选，避免按游标扫描时间段外的全部模型。
            filter.push_str(" AND +COALESCE(model, requested_model) > ? COLLATE BINARY");
            values.push(SqlValue::Text(after));
        }
        format!(
            "SELECT DISTINCT COALESCE(model, requested_model) AS model_key
             FROM route_request_logs{filter} ORDER BY model_key COLLATE BINARY LIMIT {}",
            PAGE_SIZE + 1
        )
    };
    result.models = transaction
        .prepare(&sql)?
        .query_map(params_from_iter(values.iter()), |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    if result.models.len() > PAGE_SIZE {
        result.models.truncate(PAGE_SIZE);
        result.next_cursor = result.models.last().cloned();
    }
    Ok(result)
}

#[cfg(test)]
pub(crate) fn query_route_request_log_stats(
    root: &Path,
    backend: RouteRequestLogBackend,
    query: RouteRequestLogQuery,
) -> anyhow::Result<RouteRequestLogAnalytics> {
    query_route_request_log_stats_with_model_aliases(root, backend, query, Default::default())
}

pub(crate) fn query_route_request_log_stats_with_model_aliases(
    root: &Path,
    backend: RouteRequestLogBackend,
    query: RouteRequestLogQuery,
    model_aliases: RouteRequestLogModelAliases,
) -> anyhow::Result<RouteRequestLogAnalytics> {
    let mut query = normalize_stats_query(query)?;
    let to = query.to_unix_ms.unwrap_or_else(unix_timestamp_ms);
    let from = query
        .from_unix_ms
        .unwrap_or_else(|| to.saturating_sub(DAY_MS));
    let queryable = backend == RouteRequestLogBackend::Sqlite;
    let bucket_ms = if to - from <= 7 * DAY_MS {
        DAY_MS / 24
    } else {
        DAY_MS
    };
    let path = root.join(SQLITE_FILE_NAME);
    let db_size = log_file_size(&path)?;
    let mut result = RouteRequestLogAnalytics {
        status: if queryable { "ok" } else { "unavailable" },
        backend: if queryable { "sqlite" } else { "ndjson" },
        queryable,
        reason: (!queryable).then_some("ndjson_not_queryable"),
        from_unix_ms: from,
        to_unix_ms: to,
        summary: RouteRequestLogSummary::default(),
        groups: Vec::new(),
        groups_truncated: false,
        trend: Vec::new(),
        daily_trend: Vec::new(),
        bucket_ms,
        database_bytes: db_size.unwrap_or(0),
        wal_bytes: log_file_size(&root.join(format!("{SQLITE_FILE_NAME}-wal")))?.unwrap_or(0),
    };
    if !queryable || db_size.is_none() {
        return Ok(result);
    }
    let mut connection = open_query_connection(&path)?;
    let transaction = connection.transaction()?;
    let optional_columns = sqlite_optional_columns(&transaction)?;
    if query.official_account_id.is_some() && !optional_columns.official_account {
        return Ok(result);
    }
    if query.all_time {
        // Use the same filters and snapshot as the aggregates, excluding future timestamps.
        query.cursor_mode = true;
        query.from_unix_ms = Some(0);
        query.to_unix_ms = Some(to);
        let (where_clause, values) =
            sqlite_query_filters(&query, optional_columns.official_account);
        let earliest: Option<u64> = transaction.query_row(
            &format!("SELECT MIN(timestamp_unix_ms) FROM route_request_logs{where_clause}"),
            params_from_iter(values.iter()),
            |row| row_optional_u64(row, 0),
        )?;
        result.from_unix_ms = earliest.unwrap_or(from);
        query.from_unix_ms = Some(result.from_unix_ms);
        let span = to - result.from_unix_ms;
        result.bucket_ms = if span <= 7 * DAY_MS {
            DAY_MS / 24
        } else {
            span.div_ceil(366 * DAY_MS).max(1) * DAY_MS
        };
    }
    let (where_clause, values) = sqlite_query_filters(&query, optional_columns.official_account);
    let bucket_ms = to_i64(result.bucket_ms);
    let group_kind = query.group_by.filter(|kind| {
        *kind != RouteRequestLogGroupBy::OfficialAccount || optional_columns.official_account
    });
    // 固定列索引见 StatRow::read；分组列追加在索引 14 起，避免多趟 GROUP BY 排序与 UDF 调用。
    let group_columns = match group_kind {
        None | Some(RouteRequestLogGroupBy::Status) => "",
        Some(RouteRequestLogGroupBy::Model) => ", model, requested_model",
        Some(RouteRequestLogGroupBy::Provider) => ", provider",
        Some(RouteRequestLogGroupBy::Protocol) => ", upstream_transport",
        Some(RouteRequestLogGroupBy::RequestKind) => ", request_kind",
        Some(RouteRequestLogGroupBy::Session) => ", codex_session_id",
        Some(RouteRequestLogGroupBy::OfficialAccount) => ", official_account_id",
    };
    // 仅按时间查询且窗口覆盖整张表时，沿表顺序读，避免按时间索引逐条回表。
    // 旧库没有时间索引时不额外扫描；其它筛选仍由 SQLite 选择索引。
    let mut scan_table = values.len() == 2
        && transaction.query_row(
            "SELECT CASE WHEN EXISTS (SELECT 1 FROM sqlite_schema
                        WHERE type='index' AND name='idx_route_request_logs_time_id')
                THEN NOT EXISTS (SELECT 1 FROM route_request_logs WHERE timestamp_unix_ms < ?)
                 AND NOT EXISTS (SELECT 1 FROM route_request_logs WHERE timestamp_unix_ms >= ?)
                ELSE 0 END",
            params_from_iter(values.iter()),
            |row| row.get::<_, bool>(0),
        )?;
    let (totals, buckets, days, groups) = 'scan: loop {
        let hint = if scan_table { " NOT INDEXED" } else { "" };
        let sql = format!(
            "SELECT timestamp_unix_ms, status, usage_reported, total_duration_ms,
                downstream_first_content_ms, ttft_ms, router_pre_upstream_ms, upstream_header_ms,
                upstream_first_byte_ms, queue_delay_ms, input_tokens, output_tokens,
                total_tokens, cached_input_tokens{group_columns}
             FROM route_request_logs{hint}{where_clause}"
        );
        let mut totals = StatisticsAggregate::default();
        let mut buckets: BTreeMap<i64, StatisticsAggregate> = BTreeMap::new();
        let mut days: BTreeMap<i64, DayAggregate> = BTreeMap::new();
        let mut groups: HashMap<String, StatisticsAggregate> = HashMap::new();
        let mut statement = transaction.prepare(&sql)?;
        let mut rows = statement.query(params_from_iter(values.iter()))?;
        while let Some(row) = rows.next()? {
            let stat = StatRow::read(row)?;
            let added = totals.observe(&stat);
            // 历史负数可能抵消中间溢出。遇到负数或溢出，按原查询顺序在同一快照重算。
            if scan_table && (added.is_err() || stat.tokens.iter().flatten().any(|&v| v < 0)) {
                scan_table = false;
                continue 'scan;
            }
            added?;
            buckets
                .entry(stat.bucket(bucket_ms))
                .or_default()
                .observe(&stat)?;
            if query.include_daily_trend {
                let day = days.entry(stat.bucket(DAY_MS as i64)).or_default();
                day.total += 1;
                day.total_tokens_known_count += stat.counts[6];
                add_tokens(&mut day.total_tokens_sum, stat.tokens[2])?;
            }
            if let Some(kind) = group_kind {
                let key: &str = match kind {
                    RouteRequestLogGroupBy::Model => model_aliases.resolve(
                        optional_text(row, 14)?,
                        optional_text(row, 15)?.unwrap_or(""),
                    ),
                    RouteRequestLogGroupBy::Status => stat.status,
                    _ => optional_text(row, 14)?.unwrap_or(""),
                };
                match groups.get_mut(key) {
                    Some(aggregate) => aggregate,
                    None => groups.entry(key.to_owned()).or_default(),
                }
                .observe(&stat)?;
            }
        }
        break (totals, buckets, days, groups);
    };
    result.summary = totals.summary();
    result.trend = buckets
        .into_iter()
        .map(|(bucket, aggregate)| {
            let summary = aggregate.summary();
            RouteRequestLogTrend {
                timestamp_unix_ms: u64::try_from(bucket).unwrap_or_default(),
                total: summary.total,
                total_tokens_sum: summary.total_tokens_sum,
                total_tokens_known_count: summary.total_tokens_known_count,
                avg_duration: summary.avg_duration,
                avg_ttft: summary.avg_ttft,
                avg_output_tokens_per_second: summary.avg_output_tokens_per_second,
                avg_downstream_first_content: summary.avg_downstream_first_content,
            }
        })
        .collect();
    if group_kind.is_some() {
        let mut ranked = groups
            .iter()
            .map(|(key, group)| {
                let value = if query.group_sort == Some(RouteRequestLogGroupSort::Tokens) {
                    optional_u64_from_i64(group.token_sums[2])
                } else {
                    Some(group.counts[0])
                };
                (Reverse(value), key)
            })
            .collect::<Vec<_>>();
        result.groups_truncated = ranked.len() > 50;
        if result.groups_truncated {
            ranked.select_nth_unstable(50);
            ranked.truncate(50);
        }
        ranked.sort_unstable();
        result.groups = ranked
            .into_iter()
            .map(|(_, key)| RouteRequestLogGroup {
                key: key.clone(),
                summary: groups[key].summary(),
            })
            .collect();
    }
    if query.include_daily_trend {
        result.daily_trend = days
            .into_iter()
            .map(|(day, aggregate)| RouteRequestLogDailyTrend {
                timestamp_unix_ms: u64::try_from(day).unwrap_or_default(),
                total: aggregate.total,
                total_tokens_sum: optional_u64_from_i64(aggregate.total_tokens_sum),
                total_tokens_known_count: aggregate.total_tokens_known_count,
            })
            .collect();
    }
    transaction.commit()?;
    Ok(result)
}

#[derive(Clone, Copy, Default)]
struct RouteRequestLogOptionalColumns {
    diagnostics: bool,
    /// Billing tier columns used by the pricing estimate.
    tiers: bool,
    /// The per-route official account id.
    official_account: bool,
    /// Request body shape summary columns written for every request.
    request_shape: bool,
    /// 上游响应头列随 schema 版本 11 加入，旧库尚未迁移时按缺失处理。
    response_headers: bool,
    /// 上游回报的实际使用模型列随 schema 版本 12 加入。
    response_model: bool,
    concurrency_wait: bool,
}

// 同一路径可能恢复成旧版备份，按本次查询事务内的实际表结构选择字段。
fn sqlite_optional_columns(
    connection: &Connection,
) -> rusqlite::Result<RouteRequestLogOptionalColumns> {
    let table = connection.prepare("SELECT * FROM route_request_logs LIMIT 0")?;
    let has = |name| table.column_index(name).is_ok();
    Ok(RouteRequestLogOptionalColumns {
        diagnostics: ["route_decision", "upstream_attempts", "attempts_omitted"]
            .into_iter()
            .all(has),
        concurrency_wait: has("concurrency_wait_ms"),
        tiers: has("service_tier") && has("requested_service_tier"),
        official_account: has("official_account_id"),
        request_shape: has("request_bytes") && has("upstream_bytes"),
        response_headers: has("upstream_response_headers"),
        response_model: has("upstream_response_model"),
    })
}

fn open_query_connection(path: &Path) -> rusqlite::Result<Connection> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(SQLITE_BUSY_TIMEOUT)?;
    connection.pragma_update(None, "query_only", "ON")?;
    let deadline = Instant::now() + Duration::from_secs(5);
    connection.progress_handler(10_000, Some(move || Instant::now() >= deadline));
    Ok(connection)
}

fn query_item_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RouteRequestLogQueryItem> {
    Ok(RouteRequestLogQueryItem {
        route_decision: row_json(row, 59)?,
        upstream_attempts: row_json(row, 60)?.unwrap_or_default(),
        attempts_omitted: row.get::<_, Option<u32>>(61)?.unwrap_or_default(),
        requested_service_tier: row.get(43)?,
        service_tier: row.get(44)?,
        request_id: row.get(0)?,
        trace_id: row.get(1)?,
        timestamp_unix_ms: row_u64(row, 2)?,
        provider: row.get(3)?,
        provider_name: row.get(4)?,
        requested_model: row.get(5)?,
        model: row.get(6)?,
        reasoning_effort: row.get(7)?,
        thinking_budget_tokens: row_optional_u64(row, 8)?,
        ttft_ms: row_optional_u64(row, 9)?,
        router_pre_upstream_ms: row_optional_u64(row, 10)?,
        upstream_first_byte_ms: row_optional_u64(row, 11)?,
        downstream_first_content_ms: row_optional_u64(row, 12)?,
        upstream_header_ms: row_optional_u64(row, 13)?,
        total_duration_ms: row_u64(row, 14)?,
        queue_delay_ms: row_u64(row, 15)?,
        concurrency_wait_ms: row_optional_u64(row, 58)?,
        input_tokens: row_optional_u64(row, 16)?,
        output_tokens: row_optional_u64(row, 17)?,
        cached_input_tokens: row_optional_u64(row, 18)?,
        cache_creation_input_tokens: row_optional_u64(row, 19)?,
        reasoning_output_tokens: row_optional_u64(row, 20)?,
        total_tokens: row_optional_u64(row, 21)?,
        usage_reported: row.get(22)?,
        usage_unavailable_reason: row.get(23)?,
        request_protocol: row.get(24)?,
        upstream_transport: row.get(25)?,
        request_kind: row.get(26)?,
        status: row.get(27)?,
        status_code: row_optional_u16(row, 28)?,
        upstream_status_code: row_optional_u16(row, 29)?,
        error_code: row.get(30)?,
        completion_reason: row.get(31)?,
        fallback_count: row_u32(row, 32)?,
        fallback_reason: row.get(33)?,
        upstream_authority: row.get(34)?,
        upstream_request_id: row.get(35)?,
        upstream_protocol: row.get(36)?,
        protocol_bridge: row.get(37)?,
        first_byte_source: row.get(38)?,
        subagent: row.get(39)?,
        upstream_error_summary: row.get(40)?,
        codex_session_id: row.get(41)?,
        codex_session_is_parent: row.get(42)?,
        upstream_request_headers: row.get(45)?,
        official_account_id: row.get(46)?,
        request_input_state: row.get(47)?,
        request_input_items: row_optional_u64(row, 48)?,
        request_has_previous_response_id: row.get(49)?,
        request_bytes: row_optional_u64(row, 50)?,
        upstream_input_state: row.get(51)?,
        upstream_input_items: row_optional_u64(row, 52)?,
        upstream_has_previous_response_id: row.get(53)?,
        upstream_bytes: row_optional_u64(row, 54)?,
        upstream_response_headers: row.get(55)?,
        upstream_response_model: row.get(56)?,
        output_tokens_per_second: row.get(57)?,
    })
}

fn row_json<T: serde::de::DeserializeOwned>(
    row: &rusqlite::Row<'_>,
    index: usize,
) -> rusqlite::Result<Option<T>> {
    let Some(value) = row.get::<_, Option<String>>(index)? else {
        return Ok(None);
    };
    if value.len() > 16 * 1024 {
        return Err(rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            std::io::Error::new(std::io::ErrorKind::InvalidData, "路由诊断超过大小上限").into(),
        ));
    }
    serde_json::from_str(&value).map(Some).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, error.into())
    })
}

fn normalize_query_value(
    value: &mut Option<String>,
    max_bytes: usize,
    label: &str,
) -> anyhow::Result<()> {
    let Some(current) = value.take() else {
        return Ok(());
    };
    let current = current.trim();
    if current.is_empty() {
        return Ok(());
    }
    if current.len() > max_bytes {
        anyhow::bail!("{label}不能超过 {max_bytes} 字节");
    }
    *value = Some(current.to_string());
    Ok(())
}

fn escape_like_pattern(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        if matches!(character, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

fn row_u64(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u64> {
    row.get::<_, i64>(index)
        .map(|value| u64::try_from(value).unwrap_or_default())
}

fn row_optional_u64(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Option<u64>> {
    row.get::<_, Option<i64>>(index)
        .map(|value| value.map(|value| u64::try_from(value).unwrap_or_default()))
}

fn row_u32(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u32> {
    row.get::<_, i64>(index)
        .map(|value| u32::try_from(value).unwrap_or_default())
}

fn row_optional_u16(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Option<u16>> {
    row.get::<_, Option<i64>>(index)
        .map(|value| value.map(|value| u16::try_from(value).unwrap_or_default()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RouteRequestLogFileStat {
    pub path: PathBuf,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RouteRequestLogInspection {
    pub files: Vec<RouteRequestLogFileStat>,
    pub linked_paths: Vec<PathBuf>,
    pub has_records: bool,
}

fn candidate_route_request_log_names(root: &Path) -> Result<Vec<OsString>, String> {
    let mut targets = vec![
        OsString::from(SQLITE_FILE_NAME),
        OsString::from(format!("{SQLITE_FILE_NAME}-wal")),
        OsString::from(format!("{SQLITE_FILE_NAME}-shm")),
        OsString::from(format!("{SQLITE_FILE_NAME}-journal")),
        OsString::from(NDJSON_FILE_NAME),
    ];
    match fs::read_dir(root) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(|error| format!("读取请求日志目录项失败：{error}"))?;
                if is_ndjson_rotated_file_name(&entry.file_name()) {
                    targets.push(entry.file_name());
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("读取请求日志目录失败：{error}")),
    }
    targets.sort();
    targets.dedup();
    Ok(targets)
}

pub(crate) fn inspect_route_request_log_files(
    root: &Path,
) -> Result<RouteRequestLogInspection, String> {
    match fs::metadata(root) {
        Ok(meta) if !meta.is_dir() => {
            return Err("请求日志根路径不是目录".to_string());
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(RouteRequestLogInspection::default());
        }
        Err(error) => return Err(format!("读取请求日志目录失败：{error}")),
    }
    let names = candidate_route_request_log_names(root)?;
    let mut inspection = RouteRequestLogInspection::default();
    let mut ndjson_non_empty = false;
    let mut sqlite_present = false;
    for name in names {
        let path = root.join(&name);
        match fs::symlink_metadata(&path) {
            Ok(meta) if crate::fs_util::is_symlink_or_reparse_point(&meta) || !meta.is_file() => {
                inspection.linked_paths.push(path);
            }
            Ok(meta) => {
                let len = meta.len();
                let name_lossy = name.to_string_lossy();
                if (name_lossy == NDJSON_FILE_NAME || is_ndjson_rotated_file_name(&name)) && len > 0
                {
                    ndjson_non_empty = true;
                }
                if name_lossy == SQLITE_FILE_NAME && len > 0 {
                    sqlite_present = true;
                }
                inspection.files.push(RouteRequestLogFileStat {
                    path,
                    size_bytes: len,
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "读取请求日志文件 {} 失败：{error}",
                    name.to_string_lossy()
                ));
            }
        }
    }
    inspection.has_records = ndjson_non_empty
        || (sqlite_present && sqlite_has_any_logged_row(&root.join(SQLITE_FILE_NAME)));
    Ok(inspection)
}

fn sqlite_has_any_logged_row(path: &Path) -> bool {
    let Ok(connection) = open_query_connection(path) else {
        // 数据库损坏或被独占锁定时保守视为存在待清理内容，不隐藏文件占用。
        return true;
    };
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM route_request_logs LIMIT 1)",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map(|exists| exists != 0)
        .unwrap_or(false)
}

pub(crate) fn clear_route_request_log_files(
    root: &Path,
    recording_enabled: bool,
) -> RouteRequestLogClearResult {
    let mut result = RouteRequestLogClearResult::empty(recording_enabled);
    match fs::metadata(root) {
        Ok(meta) if !meta.is_dir() => {
            append_clear_error(&mut result.error, "请求日志根路径不是目录".to_string());
            result.refresh_status();
            return result;
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            result.refresh_status();
            return result;
        }
        Err(error) => {
            append_clear_error(&mut result.error, format!("读取请求日志目录失败：{error}"));
            result.refresh_status();
            return result;
        }
    }
    let mut targets = vec![
        OsString::from(SQLITE_FILE_NAME),
        OsString::from(format!("{SQLITE_FILE_NAME}-wal")),
        OsString::from(format!("{SQLITE_FILE_NAME}-shm")),
        OsString::from(format!("{SQLITE_FILE_NAME}-journal")),
        OsString::from(NDJSON_FILE_NAME),
    ];

    match fs::read_dir(root) {
        Ok(entries) => {
            for entry in entries {
                match entry {
                    Ok(entry) if is_ndjson_rotated_file_name(&entry.file_name()) => {
                        targets.push(entry.file_name());
                    }
                    Ok(_) => {}
                    Err(error) => append_clear_error(
                        &mut result.error,
                        format!("读取请求日志目录项失败：{error}"),
                    ),
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            append_clear_error(&mut result.error, format!("读取请求日志目录失败：{error}"))
        }
    }

    targets.sort();
    targets.dedup();
    for file_name in targets {
        let path = root.join(&file_name);
        let size_before = match fs::symlink_metadata(&path) {
            Ok(meta) if crate::fs_util::is_symlink_or_reparse_point(&meta) || !meta.is_file() => {
                append_clear_error(
                    &mut result.error,
                    format!("拒绝删除非普通请求日志文件 {}", file_name.to_string_lossy()),
                );
                continue;
            }
            Ok(meta) => meta.len(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                append_clear_error(
                    &mut result.error,
                    format!(
                        "读取请求日志文件 {} 元数据失败：{error}",
                        file_name.to_string_lossy()
                    ),
                );
                continue;
            }
        };
        match fs::remove_file(&path) {
            Ok(()) => {
                result.removed_file_count += 1;
                result.removed_bytes = result.removed_bytes.saturating_add(size_before);
                result
                    .removed_files
                    .push(file_name.to_string_lossy().into_owned());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => append_clear_error(
                &mut result.error,
                format!(
                    "删除请求日志文件 {} 失败：{error}",
                    file_name.to_string_lossy()
                ),
            ),
        }
    }
    if result.error.is_none() {
        crate::conversation_stats::clear_turn_cache();
    }
    result.refresh_status();
    result
}

fn is_ndjson_rotated_file_name(file_name: &OsStr) -> bool {
    let Some(file_name) = file_name.to_str() else {
        return false;
    };
    let Some(index) = file_name.strip_prefix(&format!("{NDJSON_FILE_NAME}.")) else {
        return false;
    };
    !index.is_empty() && !index.starts_with('0') && index.as_bytes().iter().all(u8::is_ascii_digit)
}

fn append_clear_error(target: &mut Option<String>, error: String) {
    if let Some(current) = target {
        current.push('；');
        current.push_str(&error);
    } else {
        *target = Some(error);
    }
}

#[cfg(test)]
#[path = "query_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "query_bench.rs"]
mod benchmark;
