use std::fs;

use rusqlite::{Connection, params_from_iter};

use super::super::test_support::{queued, sample_entry};
use super::super::writer::SqliteSink;
use super::super::{
    NDJSON_FILE_NAME, RequestProtocol, RequestStatus, RequestTokenUsage, RouteRequestLogCursor,
    RouteRequestLogGroupBy, RouteRequestLogGroupSort, RouteRequestLogModelQuery,
    RouteRequestLogQuery, RouteRequestLogQueryItem, SQLITE_FILE_NAME, UpstreamTransport,
    unix_timestamp_ms,
};
use super::{
    DAY_MS, MAX_QUERY_PAGE, MAX_QUERY_PAGE_SIZE, MAX_QUERY_SEARCH_BYTES,
    RouteRequestLogModelAliases, clear_route_request_log_files, query_route_request_log_models,
    query_route_request_log_stats, query_route_request_log_stats_with_model_aliases,
    query_route_request_logs, sqlite_query_filters,
};
use crate::config::RouteRequestLogBackend;

#[test]
fn model_candidates_paginate_all_models_and_apply_account_filters() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(SQLITE_FILE_NAME);
    let mut sink = SqliteSink::open(&path, 30).unwrap();
    let mut entries = Vec::new();
    for index in 0..251 {
        let mut entry = sample_entry(&format!("request-{index}"));
        entry.timestamp_unix_ms = 1000;
        entry.model = Some(format!("model-{index:03}"));
        entry.official_account_id = Some("account-a".into());
        entries.push(queued(entry));
    }
    let mut other = sample_entry("other");
    other.timestamp_unix_ms = 1000;
    other.official_account_id = Some("account-b".into());
    entries.push(queued(other));
    sink.write_batch(&entries).unwrap();
    sink.finish().unwrap();
    let query = RouteRequestLogModelQuery {
        from_unix_ms: Some(1),
        to_unix_ms: Some(2000),
        provider: Some("provider-a".into()),
        official_account_id: Some("account-a".into()),
        after_model: None,
    };
    let first = query_route_request_log_models(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        query.clone(),
    )
    .unwrap();
    assert_eq!(first.models.len(), 200);
    assert_eq!(first.next_cursor.as_deref(), Some("model-199"));
    let next = query_route_request_log_models(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogModelQuery {
            after_model: first.next_cursor,
            ..query.clone()
        },
    )
    .unwrap();
    assert_eq!(next.models.len(), 51);
    assert_eq!(next.models.last().map(String::as_str), Some("model-250"));
    assert!(next.next_cursor.is_none());
    let unmatched = query_route_request_log_models(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogModelQuery {
            provider: Some("' OR 1=1 --".into()),
            ..query
        },
    )
    .unwrap();
    assert!(unmatched.models.is_empty());
}

#[test]
fn sqlite_cursor_and_range_statistics_preserve_boundaries_and_unknown_usage() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(SQLITE_FILE_NAME);
    let mut sink = SqliteSink::open(&path, 30).unwrap();
    let mut a = sample_entry("a");
    a.timestamp_unix_ms = 100;
    a.total_duration_ms = 0;
    a.downstream_first_content_ms = Some(0);
    a.token_usage.output_tokens = Some(150);
    a.token_usage.input_tokens = Some(5);
    a.token_usage.total_tokens = Some(10);
    a.ttft_ms = Some(0);
    let mut b = a.clone();
    b.request_id = "b".into();
    b.total_duration_ms = 900;
    b.status = RequestStatus::Failed;
    b.token_usage = RequestTokenUsage::default();
    b.token_usage.output_tokens = Some(300);
    b.usage_reported = false;
    b.downstream_first_content_ms = None;
    b.upstream_first_byte_ms = None;
    b.ttft_ms = Some(100);
    let mut c = sample_entry("c");
    c.timestamp_unix_ms = 100;
    c.total_duration_ms = 260;
    c.status = RequestStatus::Incomplete;
    c.token_usage.output_tokens = Some(160);
    c.token_usage.total_tokens = Some(20);
    c.downstream_first_content_ms = Some(60);
    c.router_pre_upstream_ms = Some(20);
    c.upstream_first_byte_ms = Some(40);
    c.ttft_ms = Some(60);
    let mut outside = sample_entry("outside");
    outside.timestamp_unix_ms = 200;
    sink.write_batch(&[queued(a), queued(b), queued(c.clone()), queued(outside)])
        .unwrap();
    sink.write_batch(&[queued(c)]).unwrap(); // Delivery replay must not duplicate statistics.
    let query = RouteRequestLogQuery {
        cursor_mode: true,
        page_size: 1,
        from_unix_ms: Some(100),
        to_unix_ms: Some(200),
        group_by: Some(RouteRequestLogGroupBy::Status),
        ..Default::default()
    };
    let first = query_route_request_logs(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        query.clone(),
    )
    .unwrap();
    assert_eq!(first.items[0].request_id, "c");
    assert!(first.has_more);
    let second_query = RouteRequestLogQuery {
        cursor: first.next_cursor,
        ..query.clone()
    };
    let second = query_route_request_logs(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        second_query.clone(),
    )
    .unwrap();
    assert_eq!(second.items[0].request_id, "b");
    // 明细行与统计口径一致：b 缺少上游首字节时间时速度保持未知。
    assert_eq!(second.items[0].output_tokens_per_second, None);
    assert_eq!(
        first.items[0].output_tokens_per_second,
        Some(160_000.0 / 200.0)
    );
    let third = query_route_request_logs(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            cursor: second.next_cursor,
            ..query.clone()
        },
    )
    .unwrap();
    assert_eq!(third.items[0].request_id, "a");
    assert!(!third.has_more);
    let stats = query_route_request_log_stats(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        second_query,
    )
    .unwrap();
    assert_eq!(stats.summary.total, 3);
    assert_eq!(stats.summary.succeeded_count, 1);
    assert_eq!(stats.summary.failed_count, 1);
    assert_eq!(stats.summary.incomplete_count, 1);
    assert_eq!(stats.summary.avg_duration, Some(386.6666666666667));
    assert_eq!(stats.summary.avg_ttft, Some(53.333333333333336));
    // a 的计时逆序，b 缺少上游首字节时间，均被排除；只剩 c 参与汇总。
    assert_eq!(stats.summary.avg_output_tokens_per_second, Some(800.0));
    assert_eq!(stats.summary.input_tokens_sum, Some(15));
    assert_eq!(stats.summary.output_tokens_sum, Some(610));
    assert_eq!(stats.summary.total_tokens_sum, Some(30));
    assert_eq!(stats.summary.total_tokens_known_count, 2);
    assert_eq!(stats.summary.usage_reported_count, 2);
    assert_eq!(stats.groups.len(), 3);
    assert_eq!(stats.trend[0].total, 3);
    assert_eq!(stats.trend[0].total_tokens_known_count, 2);
    assert_eq!(
        stats.trend[0].avg_output_tokens_per_second,
        stats.summary.avg_output_tokens_per_second
    );
    let missing = query_route_request_log_stats(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            request_id: Some("b".into()),
            ..query.clone()
        },
    )
    .unwrap();
    assert_eq!(missing.summary.total, 1);
    assert_eq!(missing.summary.total_tokens_sum, None);
    // 缺少上游首字节时间时保持未知，不回退到 ttft。
    assert_eq!(missing.summary.avg_output_tokens_per_second, None);
    let unknown_speed = query_route_request_log_stats(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            request_id: Some("a".into()),
            ..query.clone()
        },
    )
    .unwrap();
    assert_eq!(unknown_speed.summary.avg_output_tokens_per_second, None);
    let empty = query_route_request_log_stats(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            request_id: Some("absent".into()),
            ..query.clone()
        },
    )
    .unwrap();
    assert_eq!(empty.summary.total, 0);
    assert_eq!(empty.summary.avg_duration, None);
    assert_eq!(empty.summary.avg_output_tokens_per_second, None);
    assert_eq!(empty.summary.success_rate, None);
    let normalized = RouteRequestLogQuery {
        provider: Some("PROVIDER-A".into()),
        ..query
    }
    .normalize()
    .unwrap();
    let (filter, params) = sqlite_query_filters(&normalized, true);
    let connection = Connection::open(&path).unwrap();
    let plan = connection
        .prepare(&format!(
            "EXPLAIN QUERY PLAN SELECT request_id FROM route_request_logs{filter}
        ORDER BY timestamp_unix_ms DESC, request_id DESC LIMIT 2"
        ))
        .unwrap()
        .query_map(params_from_iter(params.iter()), |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
        .join(" ");
    assert!(
        plan.contains("idx_route_request_logs_provider_time"),
        "{plan}"
    );
    assert!(!plan.contains("TEMP B-TREE"), "{plan}");
}

#[test]
fn aggregate_output_speed_uses_total_tokens_over_total_generation_time() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(SQLITE_FILE_NAME);
    let mut sink = SqliteSink::open(&path, 30).unwrap();
    let mut fast = sample_entry("fast");
    fast.total_duration_ms = 1_100;
    fast.downstream_first_content_ms = Some(100);
    fast.router_pre_upstream_ms = Some(20);
    fast.upstream_first_byte_ms = Some(80);
    fast.token_usage.output_tokens = Some(100);
    let mut slow = sample_entry("slow");
    slow.request_id = "slow".into();
    slow.trace_id = "slow".into();
    slow.timestamp_unix_ms = DAY_MS + 2 * (DAY_MS / 24);
    slow.total_duration_ms = 5_000;
    slow.downstream_first_content_ms = Some(1_000);
    slow.router_pre_upstream_ms = Some(200);
    slow.upstream_first_byte_ms = Some(800);
    slow.token_usage.output_tokens = Some(500);
    sink.write_batch(&[queued(fast), queued(slow)]).unwrap();

    let stats = query_route_request_log_stats(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            from_unix_ms: Some(0),
            to_unix_ms: Some(DAY_MS + 3 * (DAY_MS / 24)),
            ..Default::default()
        },
    )
    .unwrap();
    // fast 为 1 秒 100 token，slow 为 4 秒 500 token，且落在不同时间桶。
    // 汇总仍按合格输出总量 600 除以总生成时长 5 秒，分别计算则为 100 和 125。
    assert_eq!(stats.summary.avg_output_tokens_per_second, Some(120.0));
    assert_eq!(stats.trend.len(), 2);
    assert_eq!(stats.trend[0].avg_output_tokens_per_second, Some(100.0));
    assert_eq!(stats.trend[1].avg_output_tokens_per_second, Some(125.0));
}

#[test]
fn sqlite_daily_trend_preserves_utc_days_filters_and_unknown_usage() {
    let directory = tempfile::tempdir().unwrap();
    let mut sink = SqliteSink::open(&directory.path().join(SQLITE_FILE_NAME), 30).unwrap();
    let from = DAY_MS + 100;
    let to = 6 * DAY_MS + 100;
    let entries = [
        ("before", from - 1, Some(99)),
        ("first", from, Some(10)),
        ("mixed-unknown", 2 * DAY_MS - 1, None),
        ("all-unknown", 2 * DAY_MS, None),
        ("zero", 3 * DAY_MS, Some(0)),
        ("last", to - 1, Some(20)),
        ("after", to, Some(99)),
    ]
    .into_iter()
    .map(|(id, timestamp, tokens)| {
        let mut entry = sample_entry(id);
        entry.timestamp_unix_ms = timestamp;
        entry.token_usage.total_tokens = tokens;
        queued(entry)
    })
    .collect::<Vec<_>>();
    sink.write_batch(&entries).unwrap();
    let mut excluded = sample_entry("other-model");
    excluded.timestamp_unix_ms = from;
    excluded.model = Some("excluded".into());
    sink.write_batch(&[queued(excluded)]).unwrap();
    let query = RouteRequestLogQuery {
        from_unix_ms: Some(from),
        to_unix_ms: Some(to),
        model: sample_entry("model").model,
        include_daily_trend: true,
        ..Default::default()
    };
    let stats = query_route_request_log_stats(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        query.clone(),
    )
    .unwrap();
    let actual = stats
        .daily_trend
        .iter()
        .map(|day| {
            (
                day.timestamp_unix_ms,
                day.total,
                day.total_tokens_sum,
                day.total_tokens_known_count,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actual,
        vec![
            (DAY_MS, 2, Some(10), 1),
            (2 * DAY_MS, 1, None, 0),
            (3 * DAY_MS, 1, Some(0), 1),
            (6 * DAY_MS, 1, Some(20), 1),
        ]
    );
    assert_eq!(
        stats.daily_trend.iter().map(|day| day.total).sum::<u64>(),
        stats.summary.total,
    );
    assert_eq!(
        Some(
            stats
                .daily_trend
                .iter()
                .filter_map(|day| day.total_tokens_sum)
                .sum::<u64>()
        ),
        stats.summary.total_tokens_sum,
    );
    assert_eq!(
        stats
            .daily_trend
            .iter()
            .map(|day| day.total_tokens_known_count)
            .sum::<u64>(),
        stats.summary.total_tokens_known_count,
    );
    let serialized = serde_json::to_value(&stats).unwrap();
    assert_eq!(
        serialized["dailyTrend"][1]["totalTokensSum"],
        serde_json::Value::Null,
    );
    assert_eq!(serialized["dailyTrend"][2]["totalTokensKnownCount"], 1);
    let without_daily = query_route_request_log_stats(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            include_daily_trend: false,
            ..query.clone()
        },
    )
    .unwrap();
    assert!(without_daily.daily_trend.is_empty());
    assert_eq!(without_daily.bucket_ms, stats.bucket_ms);
    assert_eq!(
        serde_json::to_value(without_daily.trend).unwrap(),
        serialized["trend"],
    );
    let absent = query_route_request_log_stats(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            request_id: Some("absent".into()),
            ..query
        },
    )
    .unwrap();
    assert!(absent.daily_trend.is_empty());
}

// 【自动化测试】本地历史 SQLite 对负数原始总和转换为 0，NULL 保持 None。
// 复用时间桶时须保持该口径、AVG 有效样本计数和官方账号筛选。
#[test]
fn statistics_bucket_reuse_preserves_signed_tokens_null_and_valid_samples() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(SQLITE_FILE_NAME);
    let mut sink = SqliteSink::open(&path, 30).unwrap();
    let from = DAY_MS;
    let to = 2 * DAY_MS;
    let entries = [
        (
            "negative",
            1,
            -40_i64,
            Some(400),
            Some((-1_i64).to_string()),
        ),
        ("zero", 1, 0, Some(400), Some((-1_i64).to_string())),
        ("positive", 1, 10, Some(800), Some((-1_i64).to_string())),
        ("null", 1, 0, Some(800), None),
        ("null-average", 1, 0, Some(800), Some("2".into())),
        ("evening-a", 1, 20, Some(1_600), Some("3".into())),
        ("evening-b", 1, -20, Some(1_600), Some("3".into())),
    ]
    .map(|(id, day_offset, total_tokens, duration, interval)| {
        let mut entry = sample_entry(id);
        entry.timestamp_unix_ms = DAY_MS * day_offset
            + match id {
                "evening-a" => 12 * (DAY_MS / 24),
                "evening-b" => 13 * (DAY_MS / 24),
                _ => 0,
            };
        entry.token_usage.total_tokens = if id == "null" {
            None
        } else {
            Some(total_tokens as u64)
        };
        entry.total_duration_ms = duration.unwrap();
        if let Some(interval) = interval {
            entry.upstream_header_ms = interval.parse().ok();
        }
        queued(entry)
    });
    sink.write_batch(&entries).unwrap();
    sink.finish().unwrap();
    drop(sink);

    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "UPDATE route_request_logs SET total_tokens=-40 WHERE request_id='negative';
             UPDATE route_request_logs SET total_tokens=NULL WHERE request_id='null';
             UPDATE route_request_logs SET total_tokens=-20 WHERE request_id='evening-b';
             UPDATE route_request_logs SET upstream_header_ms=-1 WHERE request_id='negative';
             UPDATE route_request_logs SET upstream_header_ms=-1 WHERE request_id='zero';
             UPDATE route_request_logs SET upstream_header_ms=2 WHERE request_id='positive';
             UPDATE route_request_logs SET upstream_header_ms=NULL WHERE request_id='null';
             UPDATE route_request_logs SET upstream_header_ms=-1 WHERE request_id='null-average';
             UPDATE route_request_logs SET upstream_header_ms=3 WHERE request_id='evening-a';
             UPDATE route_request_logs SET upstream_header_ms=3 WHERE request_id='evening-b';",
        )
        .unwrap();
    drop(connection);

    let stats = query_route_request_log_stats(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            from_unix_ms: Some(from),
            to_unix_ms: Some(to),
            include_daily_trend: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(stats.summary.total, 7);
    assert_eq!(stats.summary.total_tokens_sum, Some(0));
    assert_eq!(stats.summary.total_tokens_known_count, 6);
    // 负值和 NULL 不计入样本：有效值 2、3、3 分属三个时间桶，合并后为 8 / 3。
    assert_eq!(stats.summary.avg_upstream_header, Some(8.0 / 3.0));
    assert_eq!(stats.daily_trend.len(), 1);
    assert_eq!(stats.daily_trend[0].total, 7);
    assert_eq!(stats.daily_trend[0].total_tokens_sum, Some(0));
    assert_eq!(stats.daily_trend[0].total_tokens_known_count, 6);
    assert_eq!(stats.trend.len(), 3);
    let start_trend = stats
        .trend
        .iter()
        .find(|trend| trend.timestamp_unix_ms == DAY_MS)
        .unwrap_or_else(|| panic!("missing start bucket: {stats:?}"));
    let evening_trend = stats
        .trend
        .iter()
        .find(|trend| trend.timestamp_unix_ms == DAY_MS + 13 * (DAY_MS / 24))
        .unwrap();
    assert_eq!(start_trend.total_tokens_sum, Some(0));
    assert_eq!(evening_trend.total_tokens_sum, Some(0));
    assert_eq!(evening_trend.avg_duration, Some(1_600.0));

    let negative_only = query_route_request_log_stats(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            request_id: Some("negative".into()),
            from_unix_ms: Some(from),
            to_unix_ms: Some(to),
            include_daily_trend: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(negative_only.summary.total_tokens_sum, Some(0));
    assert_eq!(negative_only.daily_trend[0].total_tokens_sum, Some(0));
    assert_eq!(negative_only.trend[0].total_tokens_sum, Some(0));

    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "UPDATE route_request_logs SET official_account_id='account-a'
             WHERE request_id IN ('negative', 'positive');
             UPDATE route_request_logs SET official_account_id='account-b'
             WHERE request_id IN ('zero', 'null', 'null-average', 'evening-a', 'evening-b');",
        )
        .unwrap();
    drop(connection);
    let filtered = query_route_request_log_stats(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            from_unix_ms: Some(from),
            to_unix_ms: Some(to),
            official_account_id: Some("account-a".into()),
            include_daily_trend: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(filtered.summary.total, 2);
    assert_eq!(filtered.summary.total_tokens_sum, Some(0));
    assert_eq!(filtered.daily_trend.len(), 1);
    assert_eq!(filtered.daily_trend[0].total, 2);
}

#[test]
fn sqlite_all_time_statistics_preserve_history_and_bound_buckets() {
    let directory = tempfile::tempdir().unwrap();
    let mut sink = SqliteSink::open(&directory.path().join(SQLITE_FILE_NAME), 30).unwrap();
    let now = unix_timestamp_ms();
    let earliest = now - 800 * DAY_MS;
    let entries = (0..800)
        .map(|index| {
            let mut entry = sample_entry(&format!("history-{index}"));
            entry.timestamp_unix_ms = earliest + index * DAY_MS;
            queued(entry)
        })
        .collect::<Vec<_>>();
    sink.write_batch(&entries).unwrap();
    let mut excluded = sample_entry("excluded-earlier-provider");
    excluded.timestamp_unix_ms = 1;
    excluded.provider = Some("other".into());
    sink.write_batch(&[queued(excluded)]).unwrap();
    let stats = query_route_request_log_stats(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            all_time: true,
            provider: Some("provider-a".into()),
            include_daily_trend: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(stats.summary.total, 800);
    assert_eq!(stats.daily_trend.len(), 800);
    for (index, day) in stats.daily_trend.iter().enumerate() {
        assert_eq!(
            day.timestamp_unix_ms,
            earliest / DAY_MS * DAY_MS + index as u64 * DAY_MS,
        );
        assert_eq!(day.total, 1);
        assert_eq!(
            day.total_tokens_sum,
            sample_entry("expected").token_usage.total_tokens,
        );
        assert_eq!(day.total_tokens_known_count, 1);
    }
    assert_eq!(
        Some(
            stats
                .daily_trend
                .iter()
                .filter_map(|day| day.total_tokens_sum)
                .sum::<u64>()
        ),
        stats.summary.total_tokens_sum,
    );
    assert_eq!(stats.from_unix_ms, earliest);
    assert!(stats.to_unix_ms >= now);
    assert_eq!(stats.bucket_ms % DAY_MS, 0);
    assert!(stats.trend.len() <= 367);
    assert!(stats.to_unix_ms / stats.bucket_ms - stats.from_unix_ms / stats.bucket_ms < 367);
    assert_eq!(
        stats.trend.iter().map(|bucket| bucket.total).sum::<u64>(),
        800
    );
    assert!(
        query_route_request_log_stats(
            directory.path(),
            RouteRequestLogBackend::Sqlite,
            RouteRequestLogQuery {
                from_unix_ms: Some(earliest),
                to_unix_ms: Some(now),
                ..Default::default()
            }
        )
        .is_err()
    );
}

#[test]
fn sqlite_token_group_order_applies_before_truncation_and_preserves_unknowns() {
    let directory = tempfile::tempdir().unwrap();
    let mut sink = SqliteSink::open(&directory.path().join(SQLITE_FILE_NAME), 30).unwrap();
    let mut entries = Vec::new();
    for model in 0..50 {
        for request in 0..2 {
            let mut entry = sample_entry(&format!("small-{model}-{request}"));
            entry.model = Some(format!("small-{model:02}"));
            entry.token_usage.total_tokens = Some(1);
            entries.push(queued(entry));
        }
    }
    let mut high = sample_entry("high");
    high.model = Some("high".into());
    high.status = RequestStatus::Failed;
    high.token_usage.total_tokens = Some(10_000);
    entries.push(queued(high));
    let mut unknown = sample_entry("unknown");
    unknown.model = Some("unknown".into());
    unknown.status = RequestStatus::Failed;
    unknown.token_usage = RequestTokenUsage::default();
    unknown.usage_reported = false;
    entries.push(queued(unknown));
    sink.write_batch(&entries).unwrap();
    let query = RouteRequestLogQuery {
        all_time: true,
        group_by: Some(RouteRequestLogGroupBy::Model),
        ..Default::default()
    };
    let default_order = query_route_request_log_stats(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        query.clone(),
    )
    .unwrap();
    assert_eq!(default_order.groups[0].key, "small-00");
    assert!(default_order.groups.iter().all(|group| group.key != "high"));
    let tokens = query_route_request_log_stats(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            group_sort: Some(RouteRequestLogGroupSort::Tokens),
            ..query.clone()
        },
    )
    .unwrap();
    assert_eq!(tokens.groups.len(), 50);
    assert!(tokens.groups_truncated);
    assert_eq!(tokens.groups[0].key, "high");
    assert_eq!(tokens.groups[1].key, "small-00");
    assert_eq!(tokens.summary.total_tokens_sum, Some(10_100));
    assert_eq!(tokens.summary.total_tokens_known_count, 101);
    let unknown = query_route_request_log_stats(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            group_sort: Some(RouteRequestLogGroupSort::Tokens),
            status: Some(RequestStatus::Failed),
            ..query
        },
    )
    .unwrap();
    assert_eq!(unknown.groups[0].key, "high");
    assert_eq!(unknown.groups[1].key, "unknown");
    assert_eq!(unknown.groups[1].summary.total_tokens_sum, None);
}

#[test]
fn sqlite_token_group_order_normalizes_negative_sums_before_sorting() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(SQLITE_FILE_NAME);
    let mut sink = SqliteSink::open(&path, 30).unwrap();
    let entries = [
        ("positive", "positive", Some(10_u64)),
        ("zero", "zero", Some(0_u64)),
        ("negative", "negative", Some(20_u64)),
        ("unknown", "unknown", None),
    ]
    .map(|(id, model, total_tokens)| {
        let mut entry = sample_entry(id);
        entry.model = Some(model.into());
        entry.token_usage.total_tokens = total_tokens;
        entry.usage_reported = total_tokens.is_some();
        queued(entry)
    });
    sink.write_batch(&entries).unwrap();
    drop(sink);
    Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE route_request_logs SET total_tokens = -20 WHERE request_id = 'negative'",
            [],
        )
        .unwrap();

    let stats = query_route_request_log_stats(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            all_time: true,
            group_by: Some(RouteRequestLogGroupBy::Model),
            group_sort: Some(RouteRequestLogGroupSort::Tokens),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        stats
            .groups
            .iter()
            .map(|group| group.key.as_str())
            .collect::<Vec<_>>(),
        ["positive", "negative", "zero", "unknown"]
    );
    assert_eq!(stats.groups[1].summary.total_tokens_sum, Some(0));
    assert_eq!(stats.groups[2].summary.total_tokens_sum, Some(0));
    assert_eq!(stats.groups[3].summary.total_tokens_sum, None);
}

#[test]
fn sqlite_model_alias_groups_merge_failed_and_historical_image_requests() {
    let directory = tempfile::tempdir().unwrap();
    let mut sink = SqliteSink::open(&directory.path().join(SQLITE_FILE_NAME), 30).unwrap();
    let entries = [
        ("text", "gpt", Some("gpt"), "responses", Some(100)),
        ("failed", "official/gpt", None, "responses", None),
        ("zero", "official/gpt", Some("gpt"), "responses", Some(0)),
        (
            "old-image",
            "old/image",
            Some("old/image"),
            "images",
            Some(20),
        ),
        ("image", "image", Some("image"), "images", Some(30)),
        ("old-failed", "old/image", None, "images", None),
        ("real-slash", "org/model", None, "responses", None),
        ("unknown-prefix", "unknown/gpt", None, "responses", None),
    ]
    .map(|(id, requested, model, kind, total_tokens)| {
        let mut entry = sample_entry(id);
        entry.provider = None;
        entry.provider_name = None;
        entry.requested_model = requested.into();
        entry.model = model.map(str::to_owned);
        entry.request_kind = kind.into();
        entry.token_usage = RequestTokenUsage {
            total_tokens,
            ..Default::default()
        };
        entry.usage_reported = total_tokens.is_some();
        if total_tokens.is_none() {
            entry.status = RequestStatus::Failed;
        }
        queued(entry)
    });
    sink.write_batch(&entries).unwrap();
    let query = RouteRequestLogQuery {
        from_unix_ms: Some(0),
        to_unix_ms: Some(2000),
        group_by: Some(RouteRequestLogGroupBy::Model),
        group_sort: Some(RouteRequestLogGroupSort::Tokens),
        include_daily_trend: true,
        ..Default::default()
    };
    let aliases = || {
        RouteRequestLogModelAliases::new(
            [("official/gpt".into(), "gpt".into())],
            ["gpt".into(), "image".into(), "org/model".into()],
            [("old/image".into(), "image".into())],
        )
    };
    let original = query_route_request_log_stats(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        query.clone(),
    )
    .unwrap();
    let stats = query_route_request_log_stats_with_model_aliases(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        query.clone(),
        aliases(),
    )
    .unwrap();
    assert_eq!(stats.groups.len(), 4);
    let groups = stats
        .groups
        .iter()
        .map(|group| {
            (
                group.key.as_str(),
                group.summary.total,
                group.summary.total_tokens_sum,
                group.summary.total_tokens_known_count,
                group.summary.usage_reported_count,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        groups,
        [
            ("gpt", 3, Some(100), 2, 2),
            ("image", 3, Some(50), 2, 2),
            ("org/model", 1, None, 0, 0),
            ("unknown/gpt", 1, None, 0, 0),
        ]
    );
    assert_eq!(stats.summary.total, 8);
    assert_eq!(stats.summary.total_tokens_sum, Some(150));
    assert_eq!(stats.summary.total_tokens_known_count, 4);
    assert_eq!(
        serde_json::to_value(&stats.summary).unwrap(),
        serde_json::to_value(&original.summary).unwrap()
    );
    assert_eq!(
        serde_json::to_value(&stats.trend).unwrap(),
        serde_json::to_value(&original.trend).unwrap()
    );
    assert_eq!(
        serde_json::to_value(&stats.daily_trend).unwrap(),
        serde_json::to_value(&original.daily_trend).unwrap()
    );

    // 原有模型筛选保留日志模型语义，规范化只改变所选记录的分组。
    for (model, total, known) in [("gpt", 2, 2), ("OFFICIAL/GPT", 1, 0)] {
        let filtered = query_route_request_log_stats_with_model_aliases(
            directory.path(),
            RouteRequestLogBackend::Sqlite,
            RouteRequestLogQuery {
                all_time: true,
                from_unix_ms: None,
                to_unix_ms: None,
                model: Some(model.into()),
                ..query.clone()
            },
            aliases(),
        )
        .unwrap();
        assert_eq!(filtered.from_unix_ms, 1);
        assert_eq!(filtered.summary.total, total);
        assert_eq!(filtered.summary.total_tokens_known_count, known);
        assert_eq!(filtered.groups.len(), 1);
        assert_eq!(filtered.groups[0].key, "gpt");
        assert_eq!(filtered.daily_trend[0].total, total);
    }
    let failed = query_route_request_log_stats_with_model_aliases(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            status: Some(RequestStatus::Failed),
            ..query
        },
        aliases(),
    )
    .unwrap();
    assert_eq!(failed.summary.total, 4);
    assert_eq!(failed.summary.total_tokens_sum, None);
    assert!(failed.groups.iter().all(|group| {
        group.summary.total_tokens_sum.is_none()
            && group.summary.total_tokens_known_count == 0
            && group.summary.usage_reported_count == 0
    }));
    let details = query_route_request_logs(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            request_id: Some("old-image".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(details.items[0].requested_model, "old/image");
    assert_eq!(details.items[0].model.as_deref(), Some("old/image"));
}

#[test]
fn sqlite_model_alias_groups_respect_raw_models_and_resolve_only_once() {
    let directory = tempfile::tempdir().unwrap();
    let mut sink = SqliteSink::open(&directory.path().join(SQLITE_FILE_NAME), 30).unwrap();
    let entries = [
        ("raw", "org/model", None),
        ("current", "ROUTE/ORG/MODEL", None),
        ("historical", "old/route/org/model", None),
        ("current-wins", "route/changed", None),
        ("actual", "other-selector", Some("route/org/model")),
        ("unknown", "unknown/org/model", None),
    ]
    .map(|(id, requested, model)| {
        let mut entry = sample_entry(id);
        entry.requested_model = requested.into();
        entry.model = model.map(str::to_owned);
        queued(entry)
    });
    sink.write_batch(&entries).unwrap();
    let stats = query_route_request_log_stats_with_model_aliases(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            all_time: true,
            group_by: Some(RouteRequestLogGroupBy::Model),
            ..Default::default()
        },
        RouteRequestLogModelAliases::new(
            [
                ("route/org/model".into(), "org/model".into()),
                ("route/changed".into(), "new".into()),
            ],
            ["ORG/MODEL".into(), "route/changed".into()],
            [
                ("org/model".into(), "model".into()),
                ("old/route/org/model".into(), "route/org/model".into()),
                ("route/changed".into(), "old".into()),
            ],
        ),
    )
    .unwrap();
    let groups = stats
        .groups
        .iter()
        .map(|group| (group.key.as_str(), group.summary.total))
        .collect::<Vec<_>>();
    assert_eq!(
        groups,
        [
            ("org/model", 2),
            ("route/org/model", 2),
            ("new", 1),
            ("unknown/org/model", 1)
        ]
    );
}

#[test]
fn sqlite_model_alias_groups_merge_before_ordering_and_truncation() {
    let directory = tempfile::tempdir().unwrap();
    let mut sink = SqliteSink::open(&directory.path().join(SQLITE_FILE_NAME), 30).unwrap();
    let mut entries = Vec::new();
    let mut aliases = Vec::new();
    for index in 0..60 {
        let mut entry = sample_entry(&format!("alias-{index}"));
        entry.requested_model = format!("route-{index}/merged");
        entry.model = None;
        entry.token_usage = RequestTokenUsage {
            total_tokens: (index < 50).then_some(1),
            ..Default::default()
        };
        entry.usage_reported = index < 50;
        aliases.push((entry.requested_model.clone(), "merged".into()));
        entries.push(queued(entry));
    }
    for index in 0..49 {
        let mut entry = sample_entry(&format!("other-{index}"));
        entry.model = Some(format!("other-{index:02}"));
        entry.token_usage.total_tokens = Some(2);
        entries.push(queued(entry));
    }
    sink.write_batch(&entries).unwrap();
    for group_sort in [None, Some(RouteRequestLogGroupSort::Tokens)] {
        let stats = query_route_request_log_stats_with_model_aliases(
            directory.path(),
            RouteRequestLogBackend::Sqlite,
            RouteRequestLogQuery {
                all_time: true,
                group_by: Some(RouteRequestLogGroupBy::Model),
                group_sort,
                ..Default::default()
            },
            RouteRequestLogModelAliases::new(aliases.clone(), ["merged".into()], []),
        )
        .unwrap();
        assert_eq!(stats.groups.len(), 50);
        assert!(!stats.groups_truncated);
        assert_eq!(stats.groups[0].key, "merged");
        assert_eq!(stats.groups[0].summary.total, 60);
        assert_eq!(stats.groups[0].summary.total_tokens_sum, Some(50));
        assert_eq!(stats.groups[0].summary.total_tokens_known_count, 50);
        assert_eq!(stats.summary.total, 109);
        assert_eq!(stats.summary.total_tokens_sum, Some(148));
        assert_eq!(stats.summary.total_tokens_known_count, 99);
        assert_eq!(stats.summary.usage_reported_count, 99);
        assert_eq!(
            stats
                .groups
                .iter()
                .map(|group| group.summary.total)
                .sum::<u64>(),
            stats.summary.total
        );
        assert_eq!(
            Some(
                stats
                    .groups
                    .iter()
                    .filter_map(|group| group.summary.total_tokens_sum)
                    .sum::<u64>()
            ),
            stats.summary.total_tokens_sum
        );
        assert_eq!(
            stats
                .groups
                .iter()
                .map(|group| group.summary.total_tokens_known_count)
                .sum::<u64>(),
            stats.summary.total_tokens_known_count
        );
        assert_eq!(
            stats
                .groups
                .iter()
                .map(|group| group.summary.usage_reported_count)
                .sum::<u64>(),
            stats.summary.usage_reported_count
        );
    }
}

#[test]
fn all_time_statistics_validate_parameters_and_do_not_create_database() {
    let directory = tempfile::tempdir().unwrap();
    let query: RouteRequestLogQuery = serde_json::from_value(serde_json::json!({
        "allTime": true, "groupSort": "tokens", "includeDailyTrend": true,
    }))
    .unwrap();
    assert!(query.all_time);
    assert!(query.include_daily_trend);
    assert!(!RouteRequestLogQuery::default().include_daily_trend);
    for backend in [
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogBackend::Ndjson,
    ] {
        let stats =
            query_route_request_log_stats(directory.path(), backend, query.clone()).unwrap();
        assert_eq!(stats.summary.total, 0);
        assert!(stats.trend.is_empty());
        assert!(stats.daily_trend.is_empty());
        assert!(stats.from_unix_ms < stats.to_unix_ms);
        assert_eq!(stats.queryable, backend == RouteRequestLogBackend::Sqlite);
    }
    assert!(!directory.path().join(SQLITE_FILE_NAME).exists());
    for stats_only in [
        RouteRequestLogQuery {
            all_time: true,
            ..Default::default()
        },
        RouteRequestLogQuery {
            group_sort: Some(RouteRequestLogGroupSort::Tokens),
            ..Default::default()
        },
        RouteRequestLogQuery {
            include_daily_trend: true,
            ..Default::default()
        },
    ] {
        assert!(
            query_route_request_logs(directory.path(), RouteRequestLogBackend::Sqlite, stats_only)
                .is_err()
        );
    }
    for invalid in [
        RouteRequestLogQuery {
            from_unix_ms: Some(1),
            ..query.clone()
        },
        RouteRequestLogQuery {
            to_unix_ms: Some(2),
            ..query.clone()
        },
        RouteRequestLogQuery {
            cursor_mode: true,
            ..query.clone()
        },
        RouteRequestLogQuery {
            cursor: Some(RouteRequestLogCursor {
                timestamp_unix_ms: 1,
                request_id: "one".into(),
            }),
            ..query.clone()
        },
    ] {
        assert!(
            query_route_request_log_stats(
                directory.path(),
                RouteRequestLogBackend::Sqlite,
                invalid
            )
            .is_err()
        );
    }
    let _sink = SqliteSink::open(&directory.path().join(SQLITE_FILE_NAME), 30).unwrap();
    let empty =
        query_route_request_log_stats(directory.path(), RouteRequestLogBackend::Sqlite, query)
            .unwrap();
    assert_eq!(empty.summary.total, 0);
    assert!(empty.trend.is_empty());
    assert!(empty.daily_trend.is_empty());
    assert!(empty.from_unix_ms < empty.to_unix_ms);
}

#[test]
fn sqlite_analytics_rejects_invalid_ranges_and_grouping() {
    for query in [
        RouteRequestLogQuery {
            from_unix_ms: Some(200),
            to_unix_ms: Some(100),
            ..Default::default()
        },
        RouteRequestLogQuery {
            from_unix_ms: Some(0),
            to_unix_ms: Some(367 * DAY_MS),
            ..Default::default()
        },
        RouteRequestLogQuery {
            cursor: Some(RouteRequestLogCursor {
                timestamp_unix_ms: 1,
                request_id: "".into(),
            }),
            ..Default::default()
        },
    ] {
        assert!(query.normalize().is_err());
    }
}

#[test]
fn last_turn_stats_query_isolates_window_and_runtime_with_session_time_index() {
    use crate::conversation_stats::{RuntimeHistoryBoundary, TurnWindow};
    let root = tempfile::tempdir().unwrap();
    let connection = Connection::open(root.path().join(SQLITE_FILE_NAME)).unwrap();
    connection.execute_batch("CREATE TABLE route_request_logs (
        request_id TEXT PRIMARY KEY, codex_session_id TEXT, timestamp_unix_ms INTEGER,
        request_kind TEXT, codex_session_is_parent INTEGER, total_duration_ms INTEGER,
        router_pre_upstream_ms INTEGER, downstream_first_content_ms INTEGER,
        upstream_first_byte_ms INTEGER, output_tokens INTEGER);
        CREATE INDEX idx_route_request_logs_session_time ON route_request_logs(codex_session_id, timestamp_unix_ms);
        INSERT INTO route_request_logs VALUES
        ('old','own',99,'responses',0,10000,100,200,200,9999),
        ('first','own',101,'responses',0,1300,100,300,200,100),
        ('second','local:own',200,'responses',0,3300,100,500,200,600),
        ('same-ms-historical','own',300,'responses',0,1300,100,300,200,100),
        ('parent','own',200,'responses',1,1300,100,300,200,9999),
        ('compact','own',200,'responses_compact',0,1300,100,300,200,9999),
        ('runtime','own',300,'responses',0,1300,100,300,200,500),
        ('next','own',401,'responses',0,1300,100,300,200,9999),
        ('foreign','foreign',200,'responses',0,1300,100,300,200,9999);
        WITH RECURSIVE seq(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM seq WHERE x < 10000)
        INSERT INTO route_request_logs SELECT 'history-' || x,'own',0,'responses',0,1300,100,300,200,9999 FROM seq;").unwrap();
    let window = TurnWindow {
        id: "turn".into(),
        started_at_unix_ms: 100,
        completed_at_unix_ms: Some(400),
    };
    let boundary = RuntimeHistoryBoundary {
        timestamp_unix_ms: 300,
        request_ids: std::collections::HashSet::from(["runtime".into()]),
        exclude_entire_millisecond: false,
    };
    let totals = super::last_turn_recorded_stats(root.path(), "own", &window, Some(&boundary))
        .unwrap()
        .unwrap();
    assert_eq!(totals.requests, 3);
    assert_eq!(totals.excluded_boundary_requests, 0);
    assert_eq!(totals.generation.speed(), Some(160.0));
    assert_eq!(totals.model_duration_ms, 5600);
    assert_eq!(
        (totals.ttft_total_ms / totals.ttft_samples as f64).round(),
        367.0
    );
    let excluded_ms = super::last_turn_recorded_stats(
        root.path(),
        "own",
        &window,
        Some(&RuntimeHistoryBoundary {
            exclude_entire_millisecond: true,
            ..boundary.clone()
        }),
    )
    .unwrap()
    .unwrap();
    assert_eq!(excluded_ms.requests, 2);
    assert_eq!(excluded_ms.generation.speed(), Some(175.0));
    assert_eq!(excluded_ms.model_duration_ms, 4400);
    let (sql, values) = super::last_turn_stats_query("own", &window, Some(&boundary));
    let plan = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap()
        .query_map(params_from_iter(values), |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
        .join(" ");
    assert!(
        plan.contains("SEARCH route_request_logs USING INDEX idx_route_request_logs_session_time"),
        "{plan}"
    );
    assert!(plan.contains("timestamp_unix_ms>?"), "{plan}");
    assert!(plan.contains("timestamp_unix_ms<?"), "{plan}");
    assert!(!plan.contains("SCAN route_request_logs"), "{plan}");
    connection
        .execute("DROP INDEX idx_route_request_logs_session_time", [])
        .unwrap();
    assert!(
        super::last_turn_recorded_stats(root.path(), "own", &window, None)
            .unwrap()
            .is_none()
    );

    let old_schema = tempfile::tempdir().unwrap();
    let old_conn = Connection::open(old_schema.path().join(SQLITE_FILE_NAME)).unwrap();
    old_conn
        .execute_batch(
            "CREATE TABLE route_request_logs (codex_session_id TEXT, timestamp_unix_ms INTEGER);
             CREATE INDEX idx_route_request_logs_session_time ON route_request_logs(codex_session_id, timestamp_unix_ms);",
        )
        .unwrap();
    assert!(
        super::last_turn_recorded_stats(old_schema.path(), "own", &window, None)
            .unwrap()
            .is_none()
    );
}

#[test]
fn last_turn_stats_excludes_boundary_milliseconds_without_hiding_partial_coverage() {
    use crate::conversation_stats::{RuntimeHistoryBoundary, TurnWindow};
    let root = tempfile::tempdir().unwrap();
    let connection = Connection::open(root.path().join(SQLITE_FILE_NAME)).unwrap();
    connection.execute_batch("CREATE TABLE route_request_logs (
        request_id TEXT PRIMARY KEY, codex_session_id TEXT, timestamp_unix_ms INTEGER,
        request_kind TEXT, codex_session_is_parent INTEGER, total_duration_ms INTEGER,
        router_pre_upstream_ms INTEGER, downstream_first_content_ms INTEGER,
        upstream_first_byte_ms INTEGER, output_tokens INTEGER);
        CREATE INDEX idx_route_request_logs_session_time ON route_request_logs(codex_session_id, timestamp_unix_ms);
        INSERT INTO route_request_logs VALUES
        ('previous-turn','own',100,'responses',0,1300,100,300,200,9000),
        ('possibly-new-turn','own',100,'responses',0,1300,100,300,200,100),
        ('inside','own',101,'responses',0,1300,100,300,200,200),
        ('end-boundary','local:own',400,'responses',0,1300,100,300,200,9000),
        ('parent-boundary','own',100,'responses',1,1300,100,300,200,9000),
        ('compact-boundary','own',400,'responses_compact',0,1300,100,300,200,9000),
        ('foreign-boundary','foreign',100,'responses',0,1300,100,300,200,9000);").unwrap();
    let mut window = TurnWindow {
        id: "turn".into(),
        started_at_unix_ms: 100,
        completed_at_unix_ms: Some(400),
    };
    // 结束边界晚于运行期接管时间，仍须在同一查询内报告其归属不明。
    let boundary = RuntimeHistoryBoundary {
        timestamp_unix_ms: 300,
        request_ids: std::collections::HashSet::from(["runtime".into()]),
        exclude_entire_millisecond: false,
    };
    let totals = super::last_turn_recorded_stats(root.path(), "own", &window, Some(&boundary))
        .unwrap()
        .unwrap();
    assert_eq!(totals.requests, 1);
    assert_eq!(totals.model_duration_ms, 1200);
    assert_eq!(totals.generation.speed(), Some(200.0));
    assert_eq!(totals.excluded_boundary_requests, 3);

    connection
        .execute(
            "DELETE FROM route_request_logs WHERE request_id = 'inside'",
            [],
        )
        .unwrap();
    let only_boundaries =
        super::last_turn_recorded_stats(root.path(), "own", &window, Some(&boundary))
            .unwrap()
            .unwrap();
    assert_eq!(only_boundaries.requests, 0);
    assert_eq!(only_boundaries.model_samples, 0);
    assert_eq!(only_boundaries.ttft_samples, 0);
    assert_eq!(only_boundaries.generation.speed(), None);
    assert_eq!(only_boundaries.excluded_boundary_requests, 3);

    window.completed_at_unix_ms = Some(100);
    let same_millisecond = super::last_turn_recorded_stats(root.path(), "own", &window, None)
        .unwrap()
        .unwrap();
    assert_eq!(same_millisecond.requests, 0);
    assert_eq!(same_millisecond.excluded_boundary_requests, 2);
}

#[test]
fn sqlite_query_paginates_in_reverse_time_order() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(SQLITE_FILE_NAME);
    let mut sink = SqliteSink::open(&path, 30).unwrap();
    let mut first = sample_entry("first");
    first.timestamp_unix_ms = 100;
    let mut second = sample_entry("second");
    second.timestamp_unix_ms = 200;
    let mut third = sample_entry("third");
    third.timestamp_unix_ms = 300;
    sink.write_batch(&[queued(first), queued(second), queued(third)])
        .unwrap();
    sink.finish().unwrap();
    drop(sink);

    let first_page = query_route_request_logs(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            page: 1,
            page_size: 2,
            ..RouteRequestLogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(first_page.total, 3);
    assert_eq!(first_page.total_pages, 2);
    assert_eq!(
        first_page
            .items
            .iter()
            .map(|item| item.request_id.as_str())
            .collect::<Vec<_>>(),
        ["third", "second"]
    );

    let second_page = query_route_request_logs(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            page: 2,
            page_size: 2,
            ..RouteRequestLogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(second_page.items[0].request_id, "first");
}

#[test]
fn sqlite_query_uses_bound_search_and_combined_filters() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(SQLITE_FILE_NAME);
    let mut sink = SqliteSink::open(&path, 30).unwrap();
    let mut matching = sample_entry("matching-request");
    matching.codex_session_id = Some("parent-session-42".into());
    matching.codex_session_is_parent = true;
    let mut other = sample_entry("other-request");
    other.provider = Some("provider-b".into());
    other.provider_name = Some("Provider B".into());
    other.model = Some("model-b".into());
    other.request_protocol = RequestProtocol::Http;
    other.status = RequestStatus::Failed;
    other.status_code = Some(500);
    other.upstream_error_summary = Some("provider quota exhausted".into());
    sink.write_batch(&[queued(matching), queued(other)])
        .unwrap();
    sink.finish().unwrap();
    drop(sink);

    let filtered = query_route_request_logs(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            search: Some("matching".into()),
            provider: Some("PROVIDER-A".into()),
            model: Some("MODEL".into()),
            status: Some(RequestStatus::Succeeded),
            protocol: Some(UpstreamTransport::HttpSse),
            ..RouteRequestLogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(filtered.total, 1);
    assert_eq!(filtered.items[0].request_id, "matching-request");

    let error_match = query_route_request_logs(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            search: Some("quota exhausted".into()),
            ..RouteRequestLogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(error_match.total, 1);
    assert_eq!(
        error_match.items[0].upstream_error_summary.as_deref(),
        Some("provider quota exhausted")
    );

    let session_match = query_route_request_logs(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            search: Some("session-42".into()),
            ..RouteRequestLogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(session_match.total, 1);
    assert_eq!(
        session_match.items[0].codex_session_id.as_deref(),
        Some("parent-session-42")
    );
    assert!(session_match.items[0].codex_session_is_parent);

    let injected = query_route_request_logs(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            search: Some("%' OR 1=1 --".into()),
            ..RouteRequestLogQuery::default()
        },
    )
    .unwrap();
    assert_eq!(injected.total, 0);
}

#[test]
fn sqlite_protocol_filter_uses_upstream_transport() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(SQLITE_FILE_NAME);
    let mut sink = SqliteSink::open(&path, 30).unwrap();
    let entries = [
        ("http", Some(UpstreamTransport::Http)),
        ("http_sse", Some(UpstreamTransport::HttpSse)),
        ("ws", Some(UpstreamTransport::WebSocket)),
        ("not-sent", None),
    ]
    .map(|(id, transport)| {
        let mut entry = sample_entry(id);
        entry.request_protocol = RequestProtocol::WebSocket;
        entry.upstream_transport = transport;
        queued(entry)
    });
    sink.write_batch(&entries).unwrap();
    sink.finish().unwrap();
    drop(sink);

    for (transport, wire) in [
        (UpstreamTransport::Http, "http"),
        (UpstreamTransport::HttpSse, "http_sse"),
        (UpstreamTransport::WebSocket, "ws"),
    ] {
        let page = query_route_request_logs(
            directory.path(),
            RouteRequestLogBackend::Sqlite,
            RouteRequestLogQuery {
                protocol: Some(transport),
                ..RouteRequestLogQuery::default()
            },
        )
        .unwrap();
        assert_eq!(page.total, 1, "{wire}");
        assert_eq!(page.items[0].request_id, wire);
        assert_eq!(page.items[0].upstream_transport.as_deref(), Some(wire));
    }
}

#[test]
fn query_missing_sqlite_is_empty_and_ndjson_is_explicitly_unavailable() {
    let directory = tempfile::tempdir().unwrap();
    let missing = query_route_request_logs(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery::default(),
    )
    .unwrap();
    assert_eq!(missing.status, "ok");
    assert!(missing.queryable);
    assert_eq!(missing.total, 0);
    assert!(missing.items.is_empty());

    let ndjson = query_route_request_logs(
        directory.path(),
        RouteRequestLogBackend::Ndjson,
        RouteRequestLogQuery::default(),
    )
    .unwrap();
    assert_eq!(ndjson.status, "unavailable");
    assert!(!ndjson.queryable);
    assert_eq!(ndjson.reason, Some("ndjson_not_queryable"));
}

#[test]
fn query_rejects_unbounded_or_invalid_parameters() {
    let directory = tempfile::tempdir().unwrap();
    for query in [
        RouteRequestLogQuery {
            page: 0,
            ..RouteRequestLogQuery::default()
        },
        RouteRequestLogQuery {
            page: MAX_QUERY_PAGE + 1,
            ..RouteRequestLogQuery::default()
        },
        RouteRequestLogQuery {
            page_size: MAX_QUERY_PAGE_SIZE + 1,
            ..RouteRequestLogQuery::default()
        },
        RouteRequestLogQuery {
            search: Some("x".repeat(MAX_QUERY_SEARCH_BYTES + 1)),
            ..RouteRequestLogQuery::default()
        },
    ] {
        assert!(
            query_route_request_logs(directory.path(), RouteRequestLogBackend::Sqlite, query)
                .is_err()
        );
    }
}

#[test]
fn query_items_serialize_with_camel_case_fields() {
    let value = serde_json::to_value(RouteRequestLogQueryItem {
        route_decision: None,
        upstream_attempts: Vec::new(),
        attempts_omitted: 0,
        requested_service_tier: None,
        service_tier: None,
        request_id: "request".into(),
        trace_id: "trace".into(),
        timestamp_unix_ms: 1,
        provider: None,
        provider_name: None,
        official_account_id: None,
        requested_model: "requested".into(),
        model: None,
        upstream_response_model: None,
        reasoning_effort: None,
        thinking_budget_tokens: None,
        ttft_ms: None,
        router_pre_upstream_ms: None,
        upstream_first_byte_ms: None,
        downstream_first_content_ms: None,
        upstream_header_ms: None,
        total_duration_ms: 1,
        queue_delay_ms: 0,
        concurrency_wait_ms: None,
        output_tokens_per_second: None,
        input_tokens: None,
        output_tokens: None,
        cached_input_tokens: None,
        cache_creation_input_tokens: None,
        reasoning_output_tokens: None,
        total_tokens: None,
        usage_reported: false,
        usage_unavailable_reason: None,
        request_protocol: "http".into(),
        upstream_transport: None,
        request_kind: "responses".into(),
        status: "succeeded".into(),
        status_code: Some(200),
        upstream_status_code: None,
        error_code: None,
        upstream_error_summary: Some("rate limit reached".into()),
        completion_reason: None,
        fallback_count: 0,
        fallback_reason: None,
        upstream_authority: None,
        upstream_request_headers: None,
        upstream_response_headers: None,
        upstream_request_id: None,
        upstream_protocol: None,
        protocol_bridge: None,
        request_input_state: Some("array".into()),
        request_input_items: Some(3),
        request_has_previous_response_id: Some(false),
        request_bytes: Some(2_048),
        upstream_input_state: Some("array".into()),
        upstream_input_items: Some(3),
        upstream_has_previous_response_id: None,
        upstream_bytes: None,
        first_byte_source: None,
        subagent: false,
        codex_session_id: Some("parent-thread".into()),
        codex_session_is_parent: true,
    })
    .unwrap();
    assert_eq!(value["requestId"], "request");
    assert_eq!(value["timestampUnixMs"], 1);
    assert_eq!(value["upstreamErrorSummary"], "rate limit reached");
    assert_eq!(value["codexSessionId"], "parent-thread");
    assert_eq!(value["codexSessionIsParent"], true);
    assert_eq!(value["requestInputState"], "array");
    assert_eq!(value["requestInputItems"], 3);
    assert_eq!(value["requestBytes"], 2_048);
    assert!(
        value
            .get("upstreamHasPreviousResponseId")
            .unwrap()
            .is_null()
    );
    assert!(value.get("upstreamBytes").unwrap().is_null());
    assert!(value.get("routerPreUpstreamMs").unwrap().is_null());
    assert!(value.get("upstreamFirstByteMs").unwrap().is_null());
    assert!(value.get("downstreamFirstContentMs").unwrap().is_null());
    assert!(value.get("outputTokensPerSecond").unwrap().is_null());
    // 上游未回报实际使用模型时该字段为空。
    assert!(value.get("upstreamResponseModel").unwrap().is_null());
    assert!(value.get("request_id").is_none());
    assert!(value.get("retryCount").is_none());
}

#[test]
fn clear_only_removes_exact_request_log_artifacts() {
    let directory = tempfile::tempdir().unwrap();
    let removable = [
        SQLITE_FILE_NAME,
        "route-requests.sqlite3-wal",
        "route-requests.sqlite3-shm",
        "route-requests.sqlite3-journal",
        NDJSON_FILE_NAME,
        "route-requests.ndjson.1",
        "route-requests.ndjson.27",
    ];
    let preserved = [
        "route-requests.sqlite3.backup",
        "route-requests.sqlite3-wal.backup",
        "route-requests.ndjson.0",
        "route-requests.ndjson.01",
        "route-requests.ndjson.backup",
        "route-requests.ndjson.2.tmp",
        "unrelated.ndjson.1",
    ];
    for file_name in removable.iter().chain(preserved.iter()) {
        fs::write(directory.path().join(file_name), b"test").unwrap();
    }

    let result = clear_route_request_log_files(directory.path(), false);

    assert_eq!(result.status, "ok");
    assert_eq!(result.removed_file_count, removable.len());
    for file_name in removable {
        assert!(!directory.path().join(file_name).exists(), "{file_name}");
    }
    for file_name in preserved {
        assert!(directory.path().join(file_name).exists(), "{file_name}");
    }
}

#[test]
fn cursor_traversal_and_direct_page_jump_apply_identical_filters() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(SQLITE_FILE_NAME);
    let mut sink = SqliteSink::open(&path, 30).unwrap();
    let mut entries = (0..61)
        .map(|index| {
            let mut entry = sample_entry(&format!("provider-a-{index:02}"));
            entry.timestamp_unix_ms = 1_000 + index;
            entry.provider = Some("A".into());
            entry.provider_name = Some("Provider A".into());
            entry.requested_model = "alias/model-a".into();
            entry.model = Some("model-a".into());
            queued(entry)
        })
        .collect::<Vec<_>>();
    let mut display_collision = sample_entry("provider-b-named-a");
    display_collision.timestamp_unix_ms = 2_000;
    display_collision.provider = Some("B".into());
    display_collision.provider_name = Some("A".into());
    display_collision.requested_model = "alias/model-a".into();
    display_collision.model = Some("model-a".into());
    entries.push(queued(display_collision));
    sink.write_batch(&entries).unwrap();

    let base_query = RouteRequestLogQuery {
        page_size: 20,
        from_unix_ms: Some(1_000),
        to_unix_ms: Some(3_000),
        provider: Some("A".into()),
        ..RouteRequestLogQuery::default()
    };
    let page_1 = query_route_request_logs(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            page: 1,
            cursor_mode: true,
            ..base_query.clone()
        },
    )
    .unwrap();
    assert_eq!(page_1.items.len(), 20);
    assert!(page_1.has_more);
    let page_2 = query_route_request_logs(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            page: 2,
            cursor_mode: true,
            cursor: page_1.next_cursor,
            ..base_query.clone()
        },
    )
    .unwrap();
    assert_eq!(page_2.items.len(), 20);
    assert!(page_2.has_more);
    let cursor_page_3 = query_route_request_logs(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            page: 3,
            cursor_mode: true,
            cursor: page_2.next_cursor,
            ..base_query.clone()
        },
    )
    .unwrap();
    let direct_page_3 = query_route_request_logs(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            page: 3,
            cursor_mode: false,
            cursor: None,
            ..base_query.clone()
        },
    )
    .unwrap();
    assert_eq!(direct_page_3.total, 61);
    assert_eq!(direct_page_3.total_pages, 4);
    assert!(cursor_page_3.has_more);
    assert!(direct_page_3.has_more);
    assert_eq!(direct_page_3.next_cursor, cursor_page_3.next_cursor);
    let cursor_ids = cursor_page_3
        .items
        .iter()
        .map(|item| item.request_id.as_str())
        .collect::<Vec<_>>();
    let direct_ids = direct_page_3
        .items
        .iter()
        .map(|item| item.request_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(direct_ids.len(), 20);
    assert_eq!(direct_ids, cursor_ids);

    // 模型已解析为其他型号时，直接按页码跳转也只按 COALESCE(model, requested_model) 匹配。
    let mut redirected_model = sample_entry("redirected-model");
    redirected_model.timestamp_unix_ms = 2_500;
    redirected_model.provider = Some("A".into());
    redirected_model.requested_model = "model-a".into();
    redirected_model.model = Some("model-b".into());
    sink.write_batch(&[queued(redirected_model)]).unwrap();
    sink.finish().unwrap();

    let model_direct_page_3 = query_route_request_logs(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            page: 3,
            cursor_mode: false,
            model: Some("model-a".into()),
            ..base_query
        },
    )
    .unwrap();
    assert_eq!(model_direct_page_3.total, 61);
    let model_direct_ids = model_direct_page_3
        .items
        .iter()
        .map(|item| item.request_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(model_direct_ids, cursor_ids);
}

#[test]
fn clear_missing_or_empty_directory_is_idempotent() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("missing");

    let first = clear_route_request_log_files(&missing, false);
    let second = clear_route_request_log_files(&missing, false);

    assert_eq!(first.status, "ok");
    assert_eq!(first.removed_file_count, 0);
    assert_eq!(second, first);
}

#[test]
fn restored_legacy_database_uses_its_own_columns_at_the_same_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(SQLITE_FILE_NAME);
    let mut sink = SqliteSink::open(&path, 30).unwrap();
    sink.write_batch(&[queued(sample_entry("before-restore"))])
        .unwrap();
    sink.finish().unwrap();
    drop(sink);
    let read = || {
        query_route_request_logs(
            dir.path(),
            RouteRequestLogBackend::Sqlite,
            RouteRequestLogQuery::default(),
        )
    };
    assert_eq!(read().unwrap().items.len(), 1);
    // 用户关闭写入后在原位置恢复了尚未引入并发等待字段的数据库。
    let backup = dir.path().join("backup.sqlite");
    fs::rename(&path, &backup).unwrap();
    {
        let restored = Connection::open(&path).unwrap();
        restored
            .execute("ATTACH DATABASE ? AS backup", [backup.to_str().unwrap()])
            .unwrap();
        restored
            .execute_batch(
                "CREATE TABLE route_request_logs AS SELECT * FROM backup.route_request_logs;
            ALTER TABLE route_request_logs DROP COLUMN concurrency_wait_ms;",
            )
            .unwrap();
    }
    let restored = read().unwrap();
    assert_eq!(restored.items[0].request_id, "before-restore");
    assert_eq!(restored.items[0].concurrency_wait_ms, None);
}

#[test]
fn a_broken_database_path_does_not_report_successful_empty_results() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(SQLITE_FILE_NAME)).unwrap();
    let backend = RouteRequestLogBackend::Sqlite;
    assert!(query_route_request_logs(dir.path(), backend, Default::default()).is_err());
    assert!(query_route_request_log_models(dir.path(), backend, Default::default()).is_err());
    assert!(query_route_request_log_stats(dir.path(), backend, Default::default()).is_err());
}

#[test]
fn corrupted_stats_are_distinct_from_an_older_database_without_session_timing() {
    let dir = tempfile::tempdir().unwrap();
    let window = crate::conversation_stats::TurnWindow {
        id: "turn".into(),
        started_at_unix_ms: 100,
        completed_at_unix_ms: None,
    };
    fs::write(
        dir.path().join(SQLITE_FILE_NAME),
        b"this is not a SQLite database",
    )
    .unwrap();
    assert!(super::last_turn_recorded_stats(dir.path(), "session", &window, None).is_err());
}

#[test]
fn listed_models_keep_binary_order_and_fit_the_filter() {
    let dir = tempfile::tempdir().unwrap();
    let mut sink = SqliteSink::open(&dir.path().join(SQLITE_FILE_NAME), 30).unwrap();
    let long = format!("vendor/{}", "模型".repeat(60));
    let names = ["Model-Z", "model-z", &long];
    let entries = names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let mut entry = sample_entry(&format!("model-case-{index}"));
            entry.model = Some(name.to_string());
            entry.timestamp_unix_ms = 100;
            queued(entry)
        })
        .collect::<Vec<_>>();
    sink.write_batch(&entries).unwrap();
    sink.finish().unwrap();
    let models = query_route_request_log_models(
        dir.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogModelQuery {
            from_unix_ms: Some(0),
            to_unix_ms: Some(101),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(models.models, names);
    let page = query_route_request_logs(
        dir.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            model: Some(long),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].request_id, "model-case-2");
}

#[test]
fn indexed_and_legacy_model_pages_agree_across_case_range_and_cursor_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(SQLITE_FILE_NAME);
    let mut sink = SqliteSink::open(&path, 30).unwrap();
    // 同名模型重复上报，部分模型只在时间边界外出现。
    let mut expected = std::collections::BTreeSet::new();
    let mut entries = Vec::new();
    for i in 0..900 {
        let mut entry = sample_entry(&format!("row-{i}"));
        let model = match i % 300 {
            0 => "   ".to_string(),
            1 => "Model".to_string(),
            2 => "model".to_string(),
            n => format!("模型-{n:03}"),
        };
        entry.timestamp_unix_ms = if i % 7 == 0 {
            99
        } else if i % 10 == 0 {
            101
        } else {
            100
        };
        if entry.timestamp_unix_ms == 100 && !model.trim().is_empty() {
            expected.insert(model.clone());
        }
        entry.requested_model = model.clone();
        entry.model = (i % 3 != 0).then_some(model);
        entries.push(queued(entry));
    }
    // 排在所有有效模型之前的过期名称超过一页，不能提前截断游标。
    for i in 0..410 {
        let mut entry = sample_entry(&format!("older-{i}"));
        entry.timestamp_unix_ms = 99;
        entry.model = Some(format!("A-{i:03}"));
        entries.push(queued(entry));
    }
    sink.write_batch(&entries).unwrap();
    sink.finish().unwrap();
    let expected: Vec<_> = expected.into_iter().collect();
    for legacy in [false, true] {
        if legacy {
            rusqlite::Connection::open(&path)
                .unwrap()
                .execute("DROP INDEX idx_route_request_logs_model_cursor", [])
                .unwrap();
        }
        let query = |after_model| {
            query_route_request_log_models(
                dir.path(),
                RouteRequestLogBackend::Sqlite,
                RouteRequestLogModelQuery {
                    from_unix_ms: Some(100),
                    to_unix_ms: Some(101),
                    after_model,
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let first = query(None);
        assert_eq!(first.models, expected[..200]);
        assert_eq!(first.next_cursor.as_ref(), Some(&expected[199]));
        let last = query(first.next_cursor);
        assert_eq!(last.models, expected[200..]);
        assert!(last.next_cursor.is_none());
    }
}

#[test]
fn query_enums_fail_at_deserialization_with_valid_options_in_error() {
    for (body, must_mention) in [
        (r#"{"protocol":"ftp"}"#, "http_sse"),
        (r#"{"protocol":"HTTP_SSE"}"#, "http"),
        (r#"{"status":"SUCCEEDED"}"#, "succeeded"),
        (r#"{"status":"unknown"}"#, "cancelled"),
        (
            r#"{"groupBy":"model; DROP TABLE route_request_logs"}"#,
            "provider",
        ),
        (r#"{"groupBy":"modelName"}"#, "official_account"),
        (r#"{"groupSort":"count"}"#, "tokens"),
        (r#"{"groupSort":"arbitrary"}"#, "tokens"),
        (r#"{"groupby":"model"}"#, "groupBy"),
    ] {
        let error = serde_json::from_str::<RouteRequestLogQuery>(body)
            .expect_err(body)
            .to_string();
        assert!(
            error.contains(must_mention),
            "body={body} error={error} should mention {must_mention}"
        );
    }
}

#[test]
fn stats_coalesce_negative_timing_and_token_overflow_match_sql_or_fail_loudly() {
    let directory = tempfile::tempdir().unwrap();
    let db_path = directory.path().join(SQLITE_FILE_NAME);
    let mut sink = SqliteSink::open(&db_path, 30).unwrap();
    let base_ts = unix_timestamp_ms() - 10_000;
    let entries: Vec<_> = (0..4)
        .map(|i| {
            let mut entry = sample_entry(&format!("coalesce-{i}"));
            entry.timestamp_unix_ms = base_ts + i as u64;
            entry.token_usage.total_tokens = Some(10);
            entry.token_usage.input_tokens = Some(4);
            entry.token_usage.output_tokens = Some(6);
            entry.ttft_ms = Some(20);
            entry.downstream_first_content_ms = None;
            queued(entry)
        })
        .collect();
    sink.write_batch(&entries).unwrap();
    drop(sink);

    let conn = Connection::open(&db_path).unwrap();
    // 行 0：下游首内容时间为负但存在（非 NULL），COALESCE 选中 -5 后被 >= 0 排除；
    // 若错误写成 COALESCE(NULLIF(...)) 或 Rust 先过滤负值再 or(ttft)，avg_ttft 会被偷偷算成 20。
    conn.execute(
        "UPDATE route_request_logs SET downstream_first_content_ms = -5, ttft_ms = 20 WHERE request_id = 'coalesce-0'",
        [],
    )
    .unwrap();
    // 行 1：downstream 为 NULL，应回退到 ttft=30。
    conn.execute(
        "UPDATE route_request_logs SET downstream_first_content_ms = NULL, ttft_ms = 30 WHERE request_id = 'coalesce-1'",
        [],
    )
    .unwrap();
    // 行 2：downstream = 0（合法零值，不能被 or/fallback 跳过）。
    conn.execute(
        "UPDATE route_request_logs SET downstream_first_content_ms = 0, ttft_ms = 99 WHERE request_id = 'coalesce-2'",
        [],
    )
    .unwrap();

    let query = RouteRequestLogQuery {
        from_unix_ms: Some(base_ts - 1_000),
        to_unix_ms: Some(base_ts + 1_000_000),
        cursor_mode: true,
        ..Default::default()
    };
    let stats = query_route_request_log_stats(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        query.clone(),
    )
    .unwrap();
    let expected_avg: Option<f64> = conn
        .query_row(
            "SELECT AVG(CASE WHEN COALESCE(downstream_first_content_ms, ttft_ms) >= 0 \
             THEN COALESCE(downstream_first_content_ms, ttft_ms) END) FROM route_request_logs",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let expected_avg = expected_avg.unwrap();
    assert!((stats.summary.avg_ttft.unwrap() - expected_avg).abs() < 1e-9);
    // 只有 coalesce-1 (30) 和 coalesce-2 (0) 参与；行 3 ttft=20 且无 downstream 也参与 -> (30 + 0 + 20) / 3。
    assert!((stats.summary.avg_ttft.unwrap() - 50.0 / 3.0).abs() < 1e-9);
    assert_eq!(stats.summary.total_tokens_sum, Some(40));
    assert_eq!(stats.summary.input_tokens_sum, Some(16));

    // SQL SUM 整数溢出：统计必须显式报错，不能回绕或截断。
    conn.execute(
        "UPDATE route_request_logs SET total_tokens = 9223372036854775807 WHERE request_id = 'coalesce-0'",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE route_request_logs SET total_tokens = 1 WHERE request_id = 'coalesce-1'",
        [],
    )
    .unwrap();
    let read = || {
        query_route_request_log_stats(
            directory.path(),
            RouteRequestLogBackend::Sqlite,
            query.clone(),
        )
    };
    let error = read().unwrap_err();
    assert!(
        format!("{error:#}").contains("超出 SQLite 整数上限"),
        "unexpected overflow error: {error:#}"
    );

    // 同毫秒按时间索引的请求 ID 倒序累加。表里的插入顺序恰好相反，
    // 两种顺序的最终和相同，只有其中一种会在中途溢出。
    conn.execute(
        "UPDATE route_request_logs SET timestamp_unix_ms = ?, total_tokens = CASE request_id
           WHEN 'coalesce-2' THEN -1 WHEN 'coalesce-3' THEN 0 ELSE total_tokens END",
        [base_ts],
    )
    .unwrap();
    let stats = read().unwrap();
    assert_eq!(stats.summary.total_tokens_sum, Some(i64::MAX as u64));
    conn.execute(
        "UPDATE route_request_logs SET total_tokens = CASE request_id
           WHEN 'coalesce-0' THEN -1 WHEN 'coalesce-2' THEN 9223372036854775807 ELSE total_tokens END",
        [],
    )
    .unwrap();
    let error = read().unwrap_err();
    assert!(error.to_string().contains("超出 SQLite 整数上限"));
}

#[test]
fn model_alias_groups_precedence_and_case_collision_without_udf() {
    let directory = tempfile::tempdir().unwrap();
    let mut sink = SqliteSink::open(&directory.path().join(SQLITE_FILE_NAME), 30).unwrap();
    let rows = [
        // (id, requested_model, upstream model)
        ("m-none", "Route/Org/Model", None), // model NULL -> requested_model 命中别名
        ("m-case", "route/org/model", Some("ROUTE/ORG/MODEL")), // 仅大小写差异 -> 视为选择器解析一次
        ("m-chain", "route/org/model", Some("route/org/model")), // 解析到 org/model 后不得二次命中历史别名 org/model->chained
        ("m-raw-excl", "raw/hist", None), // raw_models 屏蔽同名历史别名（大小写不敏感）
        ("m-priority", "shared/alias", None), // current 别名优先于历史别名与 raw_models
        ("m-actual", "selector-a", Some("actual-selector")), // 上游真实模型不同 -> 原样保留，即使它本身也是别名键
        ("m-untrimmed", "u", Some("  Route/Org/Model  ")),   // trim+小写后能命中别名表
        (
            "m-untrimmed-selector",
            "route/org/model",
            Some("  ROUTE/ORG/MODEL  "),
        ), // equal 去空白后走 key 回退命中别名
    ];
    let entries: Vec<_> = rows
        .into_iter()
        .map(|(id, requested, model)| {
            let mut entry = sample_entry(id);
            entry.requested_model = requested.to_owned();
            entry.model = model.map(str::to_owned);
            queued(entry)
        })
        .collect();
    sink.write_batch(&entries).unwrap();

    let stats = query_route_request_log_stats_with_model_aliases(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery {
            all_time: true,
            group_by: Some(RouteRequestLogGroupBy::Model),
            ..Default::default()
        },
        RouteRequestLogModelAliases::new(
            [
                ("shared/alias".into(), "current-target".into()),
                ("actual-selector".into(), "must-not-rebind".into()),
            ],
            ["RAW/HIST".into(), "shared/alias".into()],
            [
                ("route/org/model".into(), "org/model".into()),
                ("org/model".into(), "must-not-chain".into()),
                ("raw/hist".into(), "must-not-use-historical".into()),
                (
                    "shared/alias".into(),
                    "must-not-use-historical-either".into(),
                ),
            ],
        ),
    )
    .unwrap();
    let mut groups: Vec<(String, u64)> = stats
        .groups
        .iter()
        .map(|group| (group.key.clone(), group.summary.total))
        .collect();
    groups.sort();
    assert_eq!(
        groups,
        vec![
            ("  Route/Org/Model  ".to_owned(), 1), // m-untrimmed: model 与 requested "u" 完全不同 -> 上游原值保留
            ("actual-selector".to_owned(), 1),
            ("current-target".to_owned(), 1),
            ("org/model".to_owned(), 4), // m-none + m-case + m-chain + m-untrimmed-selector
            ("raw/hist".to_owned(), 1),
        ]
    );
}

#[test]
fn stats_group_sort_binary_ties_and_top50_truncation_match_sql() {
    let directory = tempfile::tempdir().unwrap();
    let db_path = directory.path().join(SQLITE_FILE_NAME);
    let mut sink = SqliteSink::open(&db_path, 30).unwrap();
    let base_ts = unix_timestamp_ms() - 10_000;
    let mut entries = Vec::new();
    let mut index = 0;
    // 70 个模型，包含大小写混合、前导空格和重音字符，验证 BINARY 字节序与 SQL 完全一致。
    let mut names = Vec::new();
    for i in 0..70 {
        names.push(match i % 5 {
            0 => format!("model-{:02}", 70 - i),
            1 => format!("Model-{:02}", 70 - i),
            2 => format!("model_{:02}", i),
            3 => format!("  spaced-{:02}", i),
            _ => format!("é-model-{:02}", i),
        });
    }
    names.sort();
    for name in &names {
        let count = (*name.as_bytes().last().unwrap() - b'0') as usize % 3 + 1;
        for row_idx in 0..count {
            let mut entry = sample_entry(&format!("g-{index}"));
            let salt = index;
            index += 1;
            entry.timestamp_unix_ms = base_ts;
            entry.model = Some(name.clone());
            entry.token_usage.total_tokens = if row_idx == 1 && salt % 11 == 0 {
                None
            } else {
                Some(10)
            };
            entry.usage_reported = entry.token_usage.total_tokens.is_some();
            entries.push(queued(entry));
        }
    }
    sink.write_batch(&entries).unwrap();
    drop(sink);
    {
        let conn = Connection::open(&db_path).unwrap();
        for i in (0..index).step_by(7) {
            conn.execute(
                "UPDATE route_request_logs SET total_tokens = -25 WHERE request_id = ?1",
                rusqlite::params![format!("g-{i}")],
            )
            .unwrap();
        }
    }

    for group_sort in [None, Some(RouteRequestLogGroupSort::Tokens)] {
        let query = RouteRequestLogQuery {
            from_unix_ms: Some(base_ts - 1_000),
            to_unix_ms: Some(base_ts + 1_000_000),
            group_by: Some(RouteRequestLogGroupBy::Model),
            group_sort,
            ..Default::default()
        };
        let stats =
            query_route_request_log_stats(directory.path(), RouteRequestLogBackend::Sqlite, query)
                .unwrap();
        assert!(stats.groups_truncated, "70 groups must report truncation");
        assert_eq!(stats.groups.len(), 50);

        let conn = Connection::open(&db_path).unwrap();
        let order = if group_sort == Some(RouteRequestLogGroupSort::Tokens) {
            "SUM(total_tokens) IS NULL, MAX(SUM(total_tokens), 0) DESC, group_key COLLATE BINARY"
        } else {
            "COUNT(*) DESC, group_key COLLATE BINARY"
        };
        let mut stmt = conn
            .prepare(&format!(
                "SELECT COALESCE(model, requested_model) AS group_key FROM route_request_logs \
                 GROUP BY group_key ORDER BY {order} LIMIT 50"
            ))
            .unwrap();
        let expected: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let actual: Vec<String> = stats.groups.iter().map(|g| g.key.clone()).collect();
        assert_eq!(actual, expected, "group sort mismatch for {group_sort:?}");
    }
}
