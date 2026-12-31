//! 【自动化测试】请求日志统计与优化前独立聚合的结果对照，以及可选的本地性能对比。

use std::path::Path;
use std::time::Instant;

use super::super::test_support::{queued, sample_entry};
use super::super::writer::SqliteSink;
use super::super::{
    RequestStatus, RouteRequestLogDailyTrend, RouteRequestLogGroup, RouteRequestLogQuery,
    RouteRequestLogSummary, RouteRequestLogTrend, SQLITE_FILE_NAME,
};
use super::{
    DAY_MS, OUTPUT_SPEED_SUM_SQL, open_query_connection, query_route_request_log_stats,
    sqlite_optional_columns, sqlite_query_filters, summary_columns, summary_from_row,
};
use crate::config::RouteRequestLogBackend;

type BaselineStatistics = (
    RouteRequestLogSummary,
    Vec<RouteRequestLogGroup>,
    Vec<RouteRequestLogTrend>,
    Vec<RouteRequestLogDailyTrend>,
);

/// 按优化前的独立聚合顺序执行，供同一临时数据集上的前后对比使用。
fn query_baseline(root: &Path, query: &RouteRequestLogQuery) -> BaselineStatistics {
    let path = root.join(SQLITE_FILE_NAME);
    let mut connection = open_query_connection(&path).unwrap();
    let transaction = connection.transaction().unwrap();
    let optional_columns = sqlite_optional_columns(&transaction).unwrap();
    let (where_clause, values) = sqlite_query_filters(query, optional_columns.official_account);
    let columns = summary_columns();
    let summary = transaction
        .query_row(
            &format!("SELECT {columns} FROM route_request_logs{where_clause}"),
            rusqlite::params_from_iter(values.iter()),
            summary_from_row,
        )
        .unwrap();
    let groups = if query.group_by == Some(super::super::RouteRequestLogGroupBy::Model) {
        transaction
            .prepare(&format!(
                "SELECT {columns}, COALESCE(model, requested_model) AS group_key
                FROM route_request_logs{where_clause} GROUP BY group_key
                ORDER BY COUNT(*) DESC, group_key LIMIT 51"
            ))
            .unwrap()
            .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                Ok(RouteRequestLogGroup {
                    key: row.get(19)?,
                    summary: summary_from_row(row)?,
                })
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    } else {
        Vec::new()
    };
    let bucket_ms = DAY_MS / 24;
    let trend = transaction
        .prepare(&format!(
            "SELECT timestamp_unix_ms / {bucket_ms} * {bucket_ms} AS bucket,
            COUNT(*), SUM(total_tokens), COUNT(total_tokens),
            AVG(CASE WHEN total_duration_ms >= 0 THEN total_duration_ms END),
            AVG(CASE WHEN COALESCE(downstream_first_content_ms, ttft_ms) >= 0
                THEN COALESCE(downstream_first_content_ms, ttft_ms) END),
            {OUTPUT_SPEED_SUM_SQL},
            AVG(CASE WHEN downstream_first_content_ms >= 0
                THEN downstream_first_content_ms END)
            FROM route_request_logs{where_clause} GROUP BY bucket ORDER BY bucket"
        ))
        .unwrap()
        .query_map(rusqlite::params_from_iter(values.iter()), |row| {
            Ok(RouteRequestLogTrend {
                timestamp_unix_ms: super::row_u64(row, 0)?,
                total: super::row_u64(row, 1)?,
                total_tokens_sum: super::row_optional_u64(row, 2)?,
                total_tokens_known_count: super::row_u64(row, 3)?,
                avg_duration: row.get(4)?,
                avg_ttft: row.get(5)?,
                avg_output_tokens_per_second: row.get(6)?,
                avg_downstream_first_content: row.get(7)?,
            })
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    let daily_trend = transaction
        .prepare(&format!(
            "SELECT timestamp_unix_ms / {DAY_MS} * {DAY_MS} AS day,
            COUNT(*), SUM(total_tokens), COUNT(total_tokens)
            FROM route_request_logs{where_clause} GROUP BY day ORDER BY day"
        ))
        .unwrap()
        .query_map(rusqlite::params_from_iter(values.iter()), |row| {
            Ok(RouteRequestLogDailyTrend {
                timestamp_unix_ms: super::row_u64(row, 0)?,
                total: super::row_u64(row, 1)?,
                total_tokens_sum: super::row_optional_u64(row, 2)?,
                total_tokens_known_count: super::row_u64(row, 3)?,
            })
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    transaction.commit().unwrap();
    (summary, groups, trend, daily_trend)
}

/// 写入覆盖 7 天、5 条线路、20 个模型和 3 个账号的记录，返回临时目录与时间范围。
fn seed(rows: usize) -> (tempfile::TempDir, u64, u64) {
    seed_with_model_index(rows, true)
}

fn seed_with_model_index(rows: usize, with_index: bool) -> (tempfile::TempDir, u64, u64) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(SQLITE_FILE_NAME);
    let mut sink = SqliteSink::open(&path, 365).unwrap();
    if !with_index {
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute("DROP INDEX idx_route_request_logs_model_cursor", [])
            .unwrap();
    }
    let from = 2_000 * DAY_MS;
    let to = from + 7 * DAY_MS;
    for chunk_start in (0..rows).step_by(1_000) {
        let chunk_end = (chunk_start + 1_000).min(rows);
        let entries = (chunk_start..chunk_end)
            .map(|index| {
                let mut entry = sample_entry(&format!("bench-{index}"));
                entry.timestamp_unix_ms = from + (index as u64 * 7_919) % (7 * DAY_MS);
                entry.provider = Some(format!("provider-{}", index % 5));
                entry.model = Some(format!("model-{}", index % 20));
                entry.official_account_id = Some(format!("account-{}", index % 3));
                entry.total_duration_ms = 1_000 + (index % 5_000) as u64;
                entry.router_pre_upstream_ms = Some((index % 100) as u64);
                entry.upstream_first_byte_ms = Some(100 + (index % 300) as u64);
                entry.downstream_first_content_ms = Some(200 + (index % 500) as u64);
                entry.token_usage.output_tokens = Some(100 + (index % 900) as u64);
                entry.token_usage.total_tokens = Some((index % 1_000) as u64);
                entry.status = if index % 17 == 0 {
                    RequestStatus::Failed
                } else {
                    RequestStatus::Succeeded
                };
                queued(entry)
            })
            .collect::<Vec<_>>();
        sink.write_batch(&entries).unwrap();
    }
    sink.finish().unwrap();
    drop(sink);
    (directory, from, to)
}

fn statistics_query(from: u64, to: u64) -> RouteRequestLogQuery {
    RouteRequestLogQuery {
        from_unix_ms: Some(from),
        to_unix_ms: Some(to),
        group_by: Some(super::super::RouteRequestLogGroupBy::Model),
        include_daily_trend: true,
        ..Default::default()
    }
}

fn json<T: serde::Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).unwrap()
}

/// 统计结构只派生 Serialize，按 JSON 值逐项比较新旧聚合。
fn assert_matches_baseline(root: &Path, query: &RouteRequestLogQuery) {
    let current =
        query_route_request_log_stats(root, RouteRequestLogBackend::Sqlite, query.clone()).unwrap();
    let (summary, groups, trend, daily_trend) = query_baseline(root, query);
    assert_eq!(json(&current.summary), json(&summary));
    assert_eq!(json(&current.groups), json(&groups));
    assert_eq!(json(&current.trend), json(&trend));
    assert_eq!(json(&current.daily_trend), json(&daily_trend));
}

#[test]
fn statistics_match_independent_aggregates() {
    let (directory, from, to) = seed(200);
    let query = statistics_query(from, to);
    assert_matches_baseline(directory.path(), &query);
    assert_matches_baseline(
        directory.path(),
        &RouteRequestLogQuery {
            official_account_id: Some("account-1".into()),
            ..query
        },
    );
}

#[test]
#[ignore = "opt-in request-log statistics benchmark"]
fn statistics_performance() {
    const DEFAULT_ROWS: usize = 100_000;
    const RUNS: usize = 20;
    let rows = match std::env::var("CODEY_STATS_BENCH_ROWS") {
        Ok(value) => value
            .parse::<std::num::NonZeroUsize>()
            .expect("CODEY_STATS_BENCH_ROWS 必须是正整数")
            .get(),
        Err(std::env::VarError::NotPresent) => DEFAULT_ROWS,
        Err(error) => panic!("无法读取 CODEY_STATS_BENCH_ROWS：{error}"),
    };

    let (directory, from, to) = seed(rows);
    let query = statistics_query(from, to);
    assert_matches_baseline(directory.path(), &query);
    let current = || {
        query_route_request_log_stats(
            directory.path(),
            RouteRequestLogBackend::Sqlite,
            query.clone(),
        )
        .unwrap()
    };
    let baseline = || query_baseline(directory.path(), &query);
    let current_warmup = current();
    let baseline_warmup = baseline();
    let expected_groups = rows.min(20);
    assert_eq!(current_warmup.summary.total, rows as u64);
    assert_eq!(current_warmup.groups.len(), expected_groups);
    assert_eq!(baseline_warmup.0.total, rows as u64);
    assert_eq!(baseline_warmup.1.len(), expected_groups);
    let expected_daily_trend_len = baseline_warmup.3.len();
    let mut current_samples = Vec::with_capacity(RUNS);
    let mut baseline_samples = Vec::with_capacity(RUNS);
    for run in 0..RUNS {
        let current_first = run % 2 == 0;
        if current_first {
            let started = Instant::now();
            let stats = current();
            current_samples.push(started.elapsed().as_secs_f64() * 1_000.0);
            assert_eq!(stats.summary.total, rows as u64);
            assert_eq!(stats.daily_trend.len(), expected_daily_trend_len);
            let started = Instant::now();
            let stats = baseline();
            baseline_samples.push(started.elapsed().as_secs_f64() * 1_000.0);
            assert_eq!(stats.0.total, rows as u64);
        } else {
            let started = Instant::now();
            let stats = baseline();
            baseline_samples.push(started.elapsed().as_secs_f64() * 1_000.0);
            assert_eq!(stats.0.total, rows as u64);
            let started = Instant::now();
            let stats = current();
            current_samples.push(started.elapsed().as_secs_f64() * 1_000.0);
            assert_eq!(stats.summary.total, rows as u64);
        }
    }
    current_samples.sort_by(f64::total_cmp);
    baseline_samples.sort_by(f64::total_cmp);
    let percentile = |samples: &[f64], percent: usize| {
        samples[(samples.len() * percent).div_ceil(100).saturating_sub(1)]
    };
    let current_median = percentile(&current_samples, 50);
    let baseline_median = percentile(&baseline_samples, 50);
    eprintln!(
        "route-log stats benchmark: rows={rows}, runs={RUNS}, \
         baseline_median_ms={baseline_median:.3}, current_median_ms={current_median:.3}, \
         median_reduction_pct={:.1}, baseline_p95_ms={:.3}, current_p95_ms={:.3}",
        (baseline_median - current_median) * 100.0 / baseline_median,
        percentile(&baseline_samples, 95),
        percentile(&current_samples, 95),
    );
}

#[test]
#[ignore = "opt-in SQLite model pagination benchmark"]
fn request_log_candidates_latency() {
    use super::super::RouteRequestLogModelQuery;
    let (dir, from, to) = seed(100_000);
    let db = rusqlite::Connection::open(dir.path().join(SQLITE_FILE_NAME)).unwrap();
    for count in [20, 2000] {
        if count == 2000 {
            db.execute_batch(
                "UPDATE route_request_logs SET model=printf('model-%04d', rowid % 2000)",
            )
            .unwrap();
        }
        for (start, end) in [
            (from, from + 100_000),
            (to - 3_600_000, to),
            (to - DAY_MS, to),
            (from, to),
        ] {
            let expected: Vec<String> = db.prepare(
                "SELECT DISTINCT COALESCE(model, requested_model) AS name FROM route_request_logs
                 WHERE timestamp_unix_ms >= ? AND timestamp_unix_ms < ?
                 ORDER BY name COLLATE BINARY"
            ).unwrap().query_map([start, end], |row| row.get(0)).unwrap()
                .collect::<Result<_, _>>().unwrap();
            let mut samples = Vec::new();
            for _ in 0..5 {
                let started = Instant::now();
                let mut models = Vec::new();
                let mut after_model = None;
                loop {
                    let page = super::query_route_request_log_models(
                        dir.path(),
                        RouteRequestLogBackend::Sqlite,
                        RouteRequestLogModelQuery {
                            from_unix_ms: Some(start),
                            to_unix_ms: Some(end),
                            after_model,
                            ..Default::default()
                        },
                    )
                    .unwrap();
                    models.extend(page.models);
                    after_model = page.next_cursor;
                    if after_model.is_none() {
                        break;
                    }
                }
                samples.push(started.elapsed());
                assert!(models.windows(2).all(|pair| pair[0] < pair[1]));
                assert_eq!(models, expected);
                if start == from && end == to {
                    assert_eq!(models.len(), count);
                } else {
                    assert!(!models.is_empty());
                }
            }
            samples.sort();
            eprintln!(
                "request_log_candidates rows=100000 models={count} span_ms={} median={:?}",
                end - start,
                samples[2]
            );
        }
    }
}

#[test]
#[ignore = "opt-in SQLite write and file-size comparison"]
fn request_log_index_cost() {
    let mut samples = [Vec::new(), Vec::new()];
    let mut bytes = [0; 2];
    for run in 0..5 {
        for index in [run % 2, 1 - run % 2] {
            let start = Instant::now();
            let (dir, _, _) = seed_with_model_index(100_000, index == 1);
            samples[index].push(start.elapsed());
            bytes[index] = dir.path().join(SQLITE_FILE_NAME).metadata().unwrap().len();
        }
    }
    for (i, times) in samples.iter_mut().enumerate() {
        times.sort();
        eprintln!(
            "request_log_write rows=100000 index={i} median={:?} bytes={}",
            times[2], bytes[i]
        );
    }
}

#[test]
#[ignore = "opt-in request log stats with aliases A/B benchmark"]
fn stats_with_aliases_benchmark() {
    use super::super::RouteRequestLogModelAliases;
    use super::query_route_request_log_stats_with_model_aliases;
    let (dir, from, to) = seed(100_000);
    let query: RouteRequestLogQuery = serde_json::from_value(serde_json::json!({
        "fromUnixMs": from,
        "toUnixMs": to,
        "groupBy": "model",
        "includeDailyTrend": true,
    }))
    .unwrap();
    let aliases = || {
        RouteRequestLogModelAliases::new(
            (0..20).map(|i| (format!("model-{i}"), format!("source-{}", i % 5))),
            std::iter::empty(),
            std::iter::empty(),
        )
    };
    let mut samples = Vec::new();
    let mut expected = None;
    for run in 0..20 {
        let start = Instant::now();
        let stats = query_route_request_log_stats_with_model_aliases(
            dir.path(),
            RouteRequestLogBackend::Sqlite,
            query.clone(),
            aliases(),
        )
        .unwrap();
        samples.push(start.elapsed().as_secs_f64() * 1e3);
        assert_eq!(stats.summary.total, 100_000);
        if run == 0 {
            expected = Some(serde_json::to_string(&stats).unwrap());
        } else {
            assert_eq!(
                serde_json::to_string(&stats).unwrap().as_str(),
                expected.as_ref().unwrap().as_str()
            );
        }
    }
    samples.sort_by(f64::total_cmp);
    eprintln!(
        "AB_BENCH case=stats_with_aliases rows=100000 median_ms={:.3} p95_ms={:.3}",
        samples[10], samples[18]
    );
}

#[test]
#[ignore = "opt-in request log model candidates provider-filter A/B benchmark"]
fn models_provider_candidates_benchmark() {
    use super::super::RouteRequestLogModelQuery;
    use super::query_route_request_log_models;
    let (dir, from, to) = seed(100_000);
    let db = rusqlite::Connection::open(dir.path().join(SQLITE_FILE_NAME)).unwrap();
    db.execute_batch("UPDATE route_request_logs SET model = printf('model-%04d', rowid % 2000)")
        .unwrap();
    let mut samples = Vec::new();
    for _ in 0..9 {
        let start = Instant::now();
        let mut after_model = None;
        let mut total = 0;
        loop {
            let page = query_route_request_log_models(
                dir.path(),
                RouteRequestLogBackend::Sqlite,
                RouteRequestLogModelQuery {
                    from_unix_ms: Some(from),
                    to_unix_ms: Some(to),
                    provider: Some("provider-1".to_owned()),
                    after_model,
                    ..Default::default()
                },
            )
            .unwrap();
            total += page.models.len();
            after_model = page.next_cursor;
            if after_model.is_none() {
                break;
            }
        }
        samples.push(start.elapsed().as_secs_f64() * 1e3);
        assert_eq!(total, 400);
    }
    samples.sort_by(f64::total_cmp);
    eprintln!(
        "AB_BENCH case=models_provider_filter models=400 rows=100000 median_ms={:.3}",
        samples[4]
    );
}
