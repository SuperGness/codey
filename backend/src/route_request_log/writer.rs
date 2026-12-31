//! 有界队列排空、批量写入与 NDJSON/SQLite 存储维护。

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use rusqlite::{Connection, ErrorCode, params};

use super::{
    FirstByteSource, NDJSON_FILE_NAME, QueuedEntry, RequestInputState, RouteRequestLogStats,
    SQLITE_BUSY_TIMEOUT, SQLITE_FILE_NAME, UpstreamTransport, duration_millis, to_i64,
    unix_timestamp_ms,
};
use crate::config::{RouteRequestLogBackend, RouteRequestLogConfig};
use crate::error_log::{FailureMetadata, record_failure_with_metadata};
use crate::sqlite_util::table_columns;

const SQLITE_PRUNE_INTERVAL: Duration = Duration::from_secs(60 * 60);
const MAX_RETRY_BACKOFF: Duration = Duration::from_millis(2_000);
const QUEUE_FULL_REPORT_INTERVAL: Duration = Duration::from_secs(60);

pub(super) enum TryPushError {
    Full,
    Shutdown,
}

struct LogQueueState {
    entries: VecDeque<QueuedEntry>,
    shutdown_at: Option<Instant>,
}

pub(super) struct LogWriterQueue {
    capacity: usize,
    state: Mutex<LogQueueState>,
    available: Condvar,
}

impl LogWriterQueue {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            state: Mutex::new(LogQueueState {
                entries: VecDeque::new(),
                shutdown_at: None,
            }),
            available: Condvar::new(),
        }
    }

    pub(super) fn try_push(&self, entry: QueuedEntry) -> Result<(), TryPushError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.shutdown_at.is_some() {
            return Err(TryPushError::Shutdown);
        }
        if state.entries.len() >= self.capacity {
            return Err(TryPushError::Full);
        }
        state.entries.push_back(entry);
        drop(state);
        self.available.notify_one();
        Ok(())
    }

    pub(super) fn request_shutdown(&self) -> Instant {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let started_at = *state.shutdown_at.get_or_insert_with(Instant::now);
        drop(state);
        self.available.notify_all();
        started_at
    }

    fn wait_retry(&self, duration: Duration) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let (state, _) = self
            .available
            .wait_timeout_while(state, duration, |state| state.shutdown_at.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        state.shutdown_at.is_some()
    }

    #[cfg(test)]
    pub(super) fn try_pop(&self) -> Option<QueuedEntry> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .pop_front()
    }
}

#[derive(Clone)]
pub(super) struct WorkerConfig {
    pub(super) backend: RouteRequestLogBackend,
    batch_size: usize,
    flush_interval: Duration,
    shutdown_timeout: Duration,
    max_file_bytes: u64,
    retained_files: usize,
    retention_days: u32,
    root: PathBuf,
}

impl WorkerConfig {
    pub(super) fn new(config: &RouteRequestLogConfig, root: PathBuf) -> Self {
        Self {
            backend: config.backend,
            batch_size: config.batch_size,
            flush_interval: Duration::from_millis(config.flush_interval_ms),
            shutdown_timeout: Duration::from_millis(config.shutdown_flush_timeout_ms),
            max_file_bytes: config.max_file_bytes,
            retained_files: config.retained_files,
            retention_days: config.retention_days,
            root,
        }
    }
}

pub(super) fn writer_loop(
    queue: Arc<LogWriterQueue>,
    mut sink: BatchSink,
    config: WorkerConfig,
    stats: &RouteRequestLogStats,
) {
    let batch_limit = config.batch_size.max(1);
    let mut batch = Vec::with_capacity(batch_limit);
    let mut flush_deadline: Option<Instant> = None;
    let mut overflow = QueueOverflowReport::default();
    loop {
        let mut state = queue.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(shutdown_at) = state.shutdown_at {
                drop(state);
                drain_writer_for_shutdown(
                    &queue,
                    &mut sink,
                    &mut batch,
                    stats,
                    batch_limit,
                    shutdown_at + config.shutdown_timeout,
                );
                overflow.report_if_due(queue.capacity, stats);
                return;
            }
            while batch.len() < batch_limit {
                let Some(entry) = state.entries.pop_front() else {
                    break;
                };
                if flush_deadline.is_none() {
                    flush_deadline = Some(Instant::now() + config.flush_interval);
                }
                batch.push(entry);
            }
            if batch.len() >= batch_limit {
                break;
            }
            if let Some(deadline) = flush_deadline {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (next_state, _) = queue
                    .available
                    .wait_timeout(state, deadline.saturating_duration_since(now))
                    .unwrap_or_else(PoisonError::into_inner);
                state = next_state;
            } else if let Some(prune_at) = sink.next_prune_at() {
                let now = Instant::now();
                if now >= prune_at {
                    drop(state);
                    sink.prune_if_due();
                    state = queue.state.lock().unwrap_or_else(PoisonError::into_inner);
                } else {
                    let (next_state, _) = queue
                        .available
                        .wait_timeout(state, prune_at.saturating_duration_since(now))
                        .unwrap_or_else(PoisonError::into_inner);
                    state = next_state;
                }
            } else {
                // Ndjson 后端无定期维护任务；队列空闲时无限期阻塞，消除空闲唤醒。
                state = queue
                    .available
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        }
        drop(state);

        // 运行期写入失败保留当前批次并按退避重试，绝不主动杀死 writer；
        // 收到关闭信号时带着未写批次直接进入限时排空。
        if flush_batch(&queue, &mut sink, &mut batch, stats, None) {
            overflow.report_if_due(queue.capacity, stats);
            sink.prune_if_due();
        }
        flush_deadline = None;
    }
}

#[derive(Default)]
struct QueueOverflowReport {
    reported: u64,
    next_report_at: Option<Instant>,
}

impl QueueOverflowReport {
    fn report_if_due(&mut self, capacity: usize, stats: &RouteRequestLogStats) {
        let dropped = stats.dropped_full.load(Ordering::Relaxed);
        if dropped == self.reported || self.next_report_at.is_some_and(|at| Instant::now() < at) {
            return;
        }
        self.reported = dropped;
        self.next_report_at = Some(Instant::now() + QUEUE_FULL_REPORT_INTERVAL);
        record_failure_with_metadata(
            "request_log_queue_full",
            "enqueue",
            "queue_capacity_exceeded",
            FailureMetadata {
                stage: Some("collect".to_owned()),
                recoverable: Some(true),
            },
            serde_json::json!({
                "queueCapacity": capacity,
                "droppedFull": dropped,
                "accepted": stats.accepted.load(Ordering::Relaxed),
                "entriesWritten": stats.entries_written.load(Ordering::Relaxed),
                "writeFailures": stats.write_failures.load(Ordering::Relaxed),
            }),
        );
    }
}

fn drain_writer_for_shutdown(
    queue: &LogWriterQueue,
    sink: &mut BatchSink,
    batch: &mut Vec<QueuedEntry>,
    stats: &RouteRequestLogStats,
    batch_limit: usize,
    deadline: Instant,
) {
    // 关闭后不再入队，移出剩余记录，避免在队列锁内释放大量日志。
    let mut entries = {
        let mut state = queue.state.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut state.entries)
    };
    while Instant::now() < deadline {
        let count = (batch_limit - batch.len()).min(entries.len());
        batch.extend(entries.drain(..count));
        if batch.is_empty() || !flush_batch(queue, sink, batch, stats, Some(deadline)) {
            break;
        }
    }
    let remaining = batch.len() + entries.len();
    if remaining > 0 {
        stats
            .write_dropped
            .fetch_add(remaining as u64, Ordering::Relaxed);
        record_failure_with_metadata(
            "request_log_batch_dropped",
            "drain_shutdown",
            "shutdown_retry_budget_exhausted",
            FailureMetadata {
                stage: Some("shutdown_drain".to_owned()),
                recoverable: Some(false),
            },
            serde_json::json!({
                "droppedEntries": remaining,
                "writeDropped": stats.write_dropped.load(Ordering::Relaxed),
                "reason": if Instant::now() >= deadline { "deadline" } else { "retry_limit" },
            }),
        );
    }
    if let Err(error) = sink.finish() {
        stats.write_failures.fetch_add(1, Ordering::Relaxed);
        record_failure_with_metadata(
            "request_log_writer_finish_failed",
            "finish",
            error_cause(&error),
            FailureMetadata {
                stage: Some("shutdown_finish".to_owned()),
                recoverable: Some(false),
            },
            serde_json::json!({
                "errorDetail": format!("{error:#}"),
                "entriesWritten": stats.entries_written.load(Ordering::Relaxed),
            }),
        );
    }
}

/// 只在写入成功后清空批次。退出时由排空流程统一统计未写入的记录。
fn flush_batch(
    queue: &LogWriterQueue,
    sink: &mut BatchSink,
    batch: &mut Vec<QueuedEntry>,
    stats: &RouteRequestLogStats,
    drain_deadline: Option<Instant>,
) -> bool {
    if batch.is_empty() {
        return true;
    }
    let now = Instant::now();
    for queued in batch.iter_mut() {
        queued.entry.queue_delay_ms =
            duration_millis(now.saturating_duration_since(queued.enqueued_at));
    }
    let mut attempt = 0_u32;
    loop {
        if drain_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return false;
        }
        attempt += 1;
        match sink.write_batch(batch) {
            Ok(()) => {
                stats
                    .entries_written
                    .fetch_add(batch.len() as u64, Ordering::Relaxed);
                batch.clear();
                return true;
            }
            Err(error) => {
                stats.write_failures.fetch_add(1, Ordering::Relaxed);
                let budget_exhausted = drain_deadline.is_some_and(|d| Instant::now() >= d);
                let last_drain_attempt =
                    drain_deadline.is_some() && (attempt >= 3 || budget_exhausted);
                log_write_failure(
                    sink,
                    attempt,
                    batch.len(),
                    last_drain_attempt,
                    &error,
                    stats,
                );
                if let Some(deadline) = drain_deadline {
                    if last_drain_attempt {
                        return false;
                    }
                    let backoff = Duration::from_millis(25 * u64::from(attempt))
                        .min(deadline.saturating_duration_since(Instant::now()));
                    thread::sleep(backoff);
                    continue;
                }
                // 正常运行的重试可被关闭信号立即唤醒，不阻塞退出。
                let backoff =
                    Duration::from_millis(25_u64 << (attempt - 1).min(7)).min(MAX_RETRY_BACKOFF);
                if queue.wait_retry(backoff) {
                    return false;
                }
            }
        }
    }
}

fn rusqlite_cause(error: &rusqlite::Error) -> String {
    if let rusqlite::Error::SqliteFailure(code, _) = error {
        return match code.code {
            ErrorCode::DatabaseBusy => "sqlite_busy".to_owned(),
            ErrorCode::DatabaseLocked => "sqlite_locked".to_owned(),
            ErrorCode::DiskFull => "sqlite_full".to_owned(),
            ErrorCode::ReadOnly => "sqlite_readonly".to_owned(),
            ErrorCode::CannotOpen => "sqlite_cantopen".to_owned(),
            other => format!("sqlite_{other:?}"),
        };
    }
    "sqlite_error".to_owned()
}

fn error_cause(error: &anyhow::Error) -> String {
    if let Some(rusqlite_error) = error.downcast_ref::<rusqlite::Error>() {
        return rusqlite_cause(rusqlite_error);
    }
    if let Some(io_error) = error.downcast_ref::<std::io::Error>() {
        return format!("io_{:?}", io_error.kind());
    }
    "storage_write_error".to_owned()
}

fn log_write_failure(
    sink: &BatchSink,
    attempt: u32,
    batch_size: usize,
    dropping: bool,
    error: &anyhow::Error,
    stats: &RouteRequestLogStats,
) {
    let backend = match sink {
        BatchSink::Ndjson(_) => "ndjson",
        BatchSink::Sqlite(_) => "sqlite",
    };
    record_failure_with_metadata(
        if dropping {
            "request_log_batch_dropped"
        } else {
            "request_log_write_failed"
        },
        "write_batch",
        error_cause(error),
        FailureMetadata {
            stage: Some(
                if dropping {
                    "drop_batch"
                } else {
                    "write_batch"
                }
                .to_owned(),
            ),
            recoverable: Some(!dropping),
        },
        serde_json::json!({
            "backend": backend,
            "attempt": attempt,
            "batchSize": batch_size,
            "errorDetail": format!("{error:#}"),
            "writeFailures": stats.write_failures.load(Ordering::Relaxed),
            "entriesWritten": stats.entries_written.load(Ordering::Relaxed),
            "droppedFull": stats.dropped_full.load(Ordering::Relaxed),
        }),
    );
}

pub(super) enum BatchSink {
    Ndjson(NdjsonSink),
    Sqlite(SqliteSink),
}

impl BatchSink {
    pub(super) fn open(config: &WorkerConfig) -> std::io::Result<Self> {
        fs::create_dir_all(&config.root)?;
        match config.backend {
            RouteRequestLogBackend::Ndjson => NdjsonSink::open(
                config.root.join(NDJSON_FILE_NAME),
                config.max_file_bytes,
                config.retained_files,
            )
            .map(Self::Ndjson),
            RouteRequestLogBackend::Sqlite => {
                SqliteSink::open(&config.root.join(SQLITE_FILE_NAME), config.retention_days)
                    .map(Self::Sqlite)
                    .map_err(std::io::Error::other)
            }
        }
    }

    fn write_batch(&mut self, batch: &[QueuedEntry]) -> anyhow::Result<()> {
        match self {
            Self::Ndjson(sink) => sink.write_batch(batch),
            Self::Sqlite(sink) => sink.write_batch(batch),
        }
    }

    fn finish(&mut self) -> anyhow::Result<()> {
        match self {
            Self::Ndjson(sink) => sink.finish(),
            Self::Sqlite(sink) => sink.finish(),
        }
    }

    fn next_prune_at(&self) -> Option<Instant> {
        match self {
            Self::Ndjson(_) => None,
            Self::Sqlite(sqlite) => Some(sqlite.next_prune_at),
        }
    }

    fn prune_if_due(&mut self) {
        if let Self::Sqlite(sqlite) = self {
            sqlite.prune_if_due();
        }
    }
}

pub(super) struct NdjsonSink {
    path: PathBuf,
    file: Option<File>,
    written_bytes: u64,
    rollback_pending: bool,
    retry_rotation_at: Option<Instant>,
    max_file_bytes: u64,
    retained_files: usize,
}

impl NdjsonSink {
    fn open(path: PathBuf, max_file_bytes: u64, retained_files: usize) -> std::io::Result<Self> {
        let mut sink = Self {
            path,
            file: None,
            written_bytes: 0,
            rollback_pending: false,
            retry_rotation_at: None,
            max_file_bytes,
            retained_files,
        };
        sink.reopen_current()?;
        Ok(sink)
    }

    fn reopen_current(&mut self) -> std::io::Result<()> {
        let mut file = open_private_file(&self.path)?;
        self.written_bytes = ensure_trailing_newline(&mut file)?;
        self.file = Some(file);
        Ok(())
    }

    // 回滚始终使用原文件句柄。上次回滚失败时，先移除整个未确认批次，
    // 包括其中已写完整的行，再允许重试或轮转。
    fn prepare_current(&mut self) -> std::io::Result<()> {
        let Some(file) = self.file.as_mut() else {
            return self.reopen_current();
        };
        let len = file.seek(SeekFrom::End(0))?;
        if self.rollback_pending && len > self.written_bytes {
            file.set_len(self.written_bytes)?;
        }
        if self.rollback_pending || len != self.written_bytes {
            self.written_bytes = ensure_trailing_newline(file)?;
            self.rollback_pending = false;
        }
        Ok(())
    }

    fn write_batch(&mut self, batch: &[QueuedEntry]) -> anyhow::Result<()> {
        let mut encoded = Vec::with_capacity(batch.len().saturating_mul(512));
        for queued in batch {
            serde_json::to_writer(&mut encoded, &queued.entry)?;
            encoded.push(b'\n');
        }
        self.prepare_current()?;
        if self.written_bytes > 0
            && self.written_bytes.saturating_add(encoded.len() as u64) > self.max_file_bytes
            && self.retry_rotation_at.is_none_or(|at| Instant::now() >= at)
            && let Err(error) = self.rotate()
        {
            // 轮转失败不能让整批日志丢失：记录故障后继续写入当前文件。
            self.retry_rotation_at = Some(Instant::now() + MAX_RETRY_BACKOFF);
            record_failure_with_metadata(
                "request_log_rotate_failed",
                "rotate_ndjson",
                format!("io_{:?}", error.kind()),
                FailureMetadata {
                    stage: Some("rotate".to_owned()),
                    recoverable: Some(true),
                },
                serde_json::json!({
                    "errorDetail": format!("{error:#}"),
                    "file": self.path.file_name().map(|n| n.to_string_lossy().into_owned()),
                }),
            );
        }
        if self.file.is_none() {
            self.reopen_current()?;
        }
        // 已按批次编码到内存，不再叠加会在析构时重试写入的缓冲区。
        let file = self.file.as_mut().expect("当前日志文件已打开");
        match file.write_all(&encoded) {
            Ok(()) => {
                self.written_bytes = self.written_bytes.saturating_add(encoded.len() as u64);
                Ok(())
            }
            Err(error) => {
                self.rollback_pending = true;
                if let Err(rollback_error) = self.prepare_current() {
                    record_failure_with_metadata(
                        "request_log_rollback_failed",
                        "truncate_ndjson",
                        format!("io_{:?}", rollback_error.kind()),
                        FailureMetadata {
                            stage: Some("rollback".to_owned()),
                            recoverable: Some(true),
                        },
                        serde_json::json!({"errorDetail": format!("{rollback_error:#}")}),
                    );
                }
                Err(error.into())
            }
        }
    }

    fn rotate(&mut self) -> std::io::Result<()> {
        // Windows 上先关闭句柄再重命名，随后由写入流程重新打开当前文件。
        self.file = None;
        self.rotate_files()
    }

    fn rotate_files(&self) -> std::io::Result<()> {
        check_log_file(&fs::symlink_metadata(&self.path)?)?;
        if self.retained_files == 0 {
            return fs::remove_file(&self.path);
        }

        // 先移出当前文件，确认可重命名后再动备份。最旧一份保留到轮转成功。
        let directory = tempfile::tempdir_in(self.path.parent().unwrap_or(Path::new(".")))?;
        let current = directory.path().join("current");
        let oldest = directory.path().join("oldest");
        let mut moved = Vec::new();
        let result = (|| {
            let mut move_file = |source: PathBuf, target: PathBuf| -> std::io::Result<()> {
                fs::rename(&source, &target)?;
                moved.push((source, target));
                Ok(())
            };
            move_file(self.path.clone(), current.clone())?;
            let last = rotated_path(&self.path, self.retained_files);
            if log_file_exists(&last)? {
                move_file(last, oldest.clone())?;
            }
            for index in (1..self.retained_files).rev() {
                let source = rotated_path(&self.path, index);
                if log_file_exists(&source)? {
                    move_file(source, rotated_path(&self.path, index + 1))?;
                }
            }
            move_file(current, rotated_path(&self.path, 1))?;
            crate::fs_util::remove_file_if_exists(&oldest)
        })();
        if let Err(error) = result {
            for (source, target) in moved.into_iter().rev() {
                if let Err(restore_error) = fs::rename(&target, &source) {
                    // 无法还原时保留暂存目录，避免自动清理仍在其中的日志。
                    let path = directory.keep();
                    return Err(std::io::Error::other(format!(
                        "轮转失败：{error}，恢复失败：{restore_error}，已保留 {}",
                        path.display()
                    )));
                }
            }
            return Err(error);
        }
        directory.close()
    }

    fn finish(&mut self) -> anyhow::Result<()> {
        if self.rollback_pending {
            self.prepare_current()?;
        }
        Ok(())
    }
}

pub(super) struct SqliteSink {
    connection: Connection,
    retention_ms: u64,
    next_prune_at: Instant,
}

impl SqliteSink {
    pub(super) fn open(path: &Path, retention_days: u32) -> anyhow::Result<Self> {
        ensure_private_sqlite_file(path)?;
        let connection = Connection::open(path)?;
        connection.busy_timeout(SQLITE_BUSY_TIMEOUT)?;
        connection.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS route_request_logs (
                request_id TEXT PRIMARY KEY,
                trace_id TEXT NOT NULL,
                timestamp_unix_ms INTEGER NOT NULL,
                provider TEXT,
                provider_name TEXT,
                official_account_id TEXT,
                requested_model TEXT NOT NULL,
                model TEXT,
                reasoning_effort TEXT,
                thinking_budget_tokens INTEGER,
                ttft_ms INTEGER,
                router_pre_upstream_ms INTEGER,
                upstream_first_byte_ms INTEGER,
                downstream_first_content_ms INTEGER,
                upstream_header_ms INTEGER,
                total_duration_ms INTEGER NOT NULL,
                queue_delay_ms INTEGER NOT NULL,
                input_tokens INTEGER,
                output_tokens INTEGER,
                cached_input_tokens INTEGER,
                cache_creation_input_tokens INTEGER,
                reasoning_output_tokens INTEGER,
                total_tokens INTEGER,
                usage_reported INTEGER NOT NULL,
                usage_unavailable_reason TEXT,
                request_protocol TEXT NOT NULL,
                upstream_transport TEXT,
                request_kind TEXT NOT NULL,
                status TEXT NOT NULL,
                status_code INTEGER,
                upstream_status_code INTEGER,
                error_code TEXT,
                upstream_error_summary TEXT,
                completion_reason TEXT,
                fallback_count INTEGER NOT NULL,
                fallback_reason TEXT,
                upstream_authority TEXT,
                upstream_request_id TEXT,
                upstream_protocol TEXT,
                protocol_bridge TEXT,
                first_byte_source TEXT,
                client_fingerprint TEXT,
                subagent INTEGER NOT NULL,
                schema_version INTEGER NOT NULL,
                codex_session_id TEXT,
                codex_session_is_parent INTEGER NOT NULL,
                requested_service_tier TEXT,
                service_tier TEXT,
                upstream_request_headers TEXT,
                upstream_response_headers TEXT,
                request_input_state TEXT,
                request_input_items INTEGER,
                request_has_previous_response_id INTEGER,
                request_bytes INTEGER,
                upstream_input_state TEXT,
                upstream_input_items INTEGER,
                upstream_has_previous_response_id INTEGER,
                upstream_bytes INTEGER,
                upstream_response_model TEXT,
                concurrency_wait_ms INTEGER
             );
             CREATE INDEX IF NOT EXISTS idx_route_request_logs_time_id
                ON route_request_logs(timestamp_unix_ms DESC, request_id DESC);
             CREATE INDEX IF NOT EXISTS idx_route_request_logs_provider_time
                ON route_request_logs(provider COLLATE NOCASE, timestamp_unix_ms DESC, request_id DESC);
             CREATE INDEX IF NOT EXISTS idx_route_request_logs_model_time
                ON route_request_logs(COALESCE(model, requested_model) COLLATE NOCASE,
                    timestamp_unix_ms DESC, request_id DESC);
             CREATE INDEX IF NOT EXISTS idx_route_request_logs_model_cursor
                ON route_request_logs(COALESCE(model, requested_model), timestamp_unix_ms);
             CREATE INDEX IF NOT EXISTS idx_route_request_logs_session_time
                ON route_request_logs(codex_session_id, timestamp_unix_ms DESC, request_id DESC);
             DROP INDEX IF EXISTS idx_route_request_logs_time;
             DROP INDEX IF EXISTS idx_route_request_logs_provider_model;
             DROP INDEX IF EXISTS idx_route_request_logs_status;
             CREATE INDEX IF NOT EXISTS idx_route_request_logs_status_time_id
                ON route_request_logs(status, timestamp_unix_ms DESC, request_id DESC);",
        )?;
        let existing_columns = table_columns(&connection, "route_request_logs")?;
        for (column, column_type) in [
            ("requested_service_tier", "TEXT"),
            ("service_tier", "TEXT"),
            ("upstream_request_headers", "TEXT"),
            ("upstream_response_headers", "TEXT"),
            ("official_account_id", "TEXT"),
            ("request_input_state", "TEXT"),
            ("request_input_items", "INTEGER"),
            ("request_has_previous_response_id", "INTEGER"),
            ("request_bytes", "INTEGER"),
            ("upstream_input_state", "TEXT"),
            ("upstream_input_items", "INTEGER"),
            ("upstream_has_previous_response_id", "INTEGER"),
            ("upstream_bytes", "INTEGER"),
            ("upstream_response_model", "TEXT"),
            ("concurrency_wait_ms", "INTEGER"),
            ("route_decision", "TEXT"),
            ("upstream_attempts", "TEXT"),
            ("attempts_omitted", "INTEGER"),
        ] {
            if !existing_columns.contains(column) {
                connection.execute_batch(&format!(
                    "ALTER TABLE route_request_logs ADD COLUMN {column} {column_type}"
                ))?;
            }
        }
        let retention_ms = u64::from(retention_days)
            .saturating_mul(24 * 60 * 60)
            .saturating_mul(1_000);
        let removed = prune_sqlite_logs(&connection, retention_ms)?;
        Ok(Self {
            connection,
            retention_ms,
            next_prune_at: Instant::now()
                + if removed == 1_000 {
                    Duration::from_secs(1)
                } else {
                    SQLITE_PRUNE_INTERVAL
                },
        })
    }

    pub(super) fn write_batch(&mut self, batch: &[QueuedEntry]) -> anyhow::Result<()> {
        let transaction = self.connection.transaction()?;
        {
            let mut statement = transaction.prepare_cached(
                "INSERT INTO route_request_logs (
                    request_id, trace_id, timestamp_unix_ms, provider, provider_name,
                    requested_model, model, reasoning_effort, thinking_budget_tokens,
                    ttft_ms, router_pre_upstream_ms, upstream_first_byte_ms,
                    downstream_first_content_ms, upstream_header_ms, total_duration_ms, queue_delay_ms,
                    input_tokens, output_tokens, cached_input_tokens,
                    cache_creation_input_tokens, reasoning_output_tokens, total_tokens,
                    usage_reported, usage_unavailable_reason, request_protocol,
                    upstream_transport, request_kind,
                    status, status_code, upstream_status_code, error_code, completion_reason,
                    fallback_count, fallback_reason, upstream_authority,
                    upstream_request_id, upstream_protocol, protocol_bridge,
                    first_byte_source, client_fingerprint, subagent, schema_version,
                    upstream_error_summary, codex_session_id, codex_session_is_parent,
                    requested_service_tier, service_tier, upstream_request_headers,
                    upstream_response_headers,
                    official_account_id, request_input_state, request_input_items,
                    request_has_previous_response_id, request_bytes,
                    upstream_input_state, upstream_input_items,
                    upstream_has_previous_response_id, upstream_bytes,
                    upstream_response_model, concurrency_wait_ms,
                    route_decision, upstream_attempts, attempts_omitted
                ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
                    ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20,
                    ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30,
                    ?31, ?32, ?33, ?34, ?35, ?36, ?37, ?38, ?39, ?40,
                    ?41, ?42, ?43, ?44, ?45, ?46, ?47, ?48, ?49, ?50,
                    ?51, ?52, ?53, ?54, ?55, ?56, ?57, ?58, ?59, ?60, ?61, ?62, ?63
                ) ON CONFLICT(request_id) DO NOTHING",
            )?;
            for queued in batch {
                let entry = &queued.entry;
                statement.execute(params![
                    entry.request_id,
                    entry.trace_id,
                    to_i64(entry.timestamp_unix_ms),
                    entry.provider,
                    entry.provider_name,
                    entry.requested_model,
                    entry.model,
                    entry.reasoning_effort,
                    entry.thinking_budget_tokens.map(to_i64),
                    entry.ttft_ms.map(to_i64),
                    entry.router_pre_upstream_ms.map(to_i64),
                    entry.upstream_first_byte_ms.map(to_i64),
                    entry.downstream_first_content_ms.map(to_i64),
                    entry.upstream_header_ms.map(to_i64),
                    to_i64(entry.total_duration_ms),
                    to_i64(entry.queue_delay_ms),
                    entry.token_usage.input_tokens.map(to_i64),
                    entry.token_usage.output_tokens.map(to_i64),
                    entry.token_usage.cached_input_tokens.map(to_i64),
                    entry.token_usage.cache_creation_input_tokens.map(to_i64),
                    entry.token_usage.reasoning_output_tokens.map(to_i64),
                    entry.token_usage.total_tokens.map(to_i64),
                    entry.usage_reported,
                    entry.usage_unavailable_reason,
                    entry.request_protocol.as_str(),
                    entry.upstream_transport.map(UpstreamTransport::as_str),
                    entry.request_kind,
                    entry.status.as_str(),
                    entry.status_code,
                    entry.upstream_status_code,
                    entry.error_code,
                    entry.completion_reason,
                    entry.fallback_count,
                    entry.fallback_reason,
                    entry.upstream_authority,
                    entry.upstream_request_id,
                    entry.upstream_protocol,
                    entry.protocol_bridge,
                    entry.first_byte_source.map(FirstByteSource::as_str),
                    entry.client_fingerprint,
                    entry.subagent,
                    entry.schema_version,
                    entry.upstream_error_summary,
                    entry.codex_session_id,
                    entry.codex_session_is_parent,
                    entry.requested_service_tier,
                    entry.service_tier,
                    entry.upstream_request_headers,
                    entry.upstream_response_headers,
                    entry.official_account_id,
                    entry.request_input_state.map(RequestInputState::as_str),
                    entry.request_input_items.map(to_i64),
                    entry.request_has_previous_response_id,
                    entry.request_bytes.map(to_i64),
                    entry.upstream_input_state.map(RequestInputState::as_str),
                    entry.upstream_input_items.map(to_i64),
                    entry.upstream_has_previous_response_id,
                    entry.upstream_bytes.map(to_i64),
                    entry.upstream_response_model,
                    entry.concurrency_wait_ms.map(to_i64),
                    entry
                        .route_decision
                        .as_ref()
                        .map(serde_json::to_string)
                        .transpose()?,
                    serde_json::to_string(&entry.upstream_attempts)?,
                    entry.attempts_omitted,
                ])?;
            }
        }
        transaction.commit()?;
        self.prune_if_due();
        Ok(())
    }

    fn prune_if_due(&mut self) {
        if Instant::now() >= self.next_prune_at {
            // Retention is maintenance, not part of accepting the current
            // batch. A prune failure must not misreport committed rows as lost.
            let removed = prune_sqlite_logs(&self.connection, self.retention_ms);
            if let Err(error) = &removed {
                record_failure_with_metadata(
                    "request_log_prune_failed",
                    "prune_sqlite",
                    rusqlite_cause(error),
                    FailureMetadata {
                        stage: Some("retention_prune".to_owned()),
                        recoverable: Some(true),
                    },
                    serde_json::json!({"errorDetail": error.to_string()}),
                );
            }
            self.next_prune_at = Instant::now()
                + match removed {
                    Ok(1_000) => Duration::from_secs(1),
                    Err(_) => Duration::from_secs(60),
                    _ => SQLITE_PRUNE_INTERVAL,
                };
        }
    }

    pub(super) fn finish(&mut self) -> anyhow::Result<()> {
        self.connection
            .execute_batch("PRAGMA wal_checkpoint(PASSIVE);")?;
        Ok(())
    }
}

fn open_private_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).read(true);
    #[cfg(unix)]
    options
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        // 回滚需要修改文件长度，Windows 的仅追加句柄没有该权限。
        options
            .write(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    }
    let file = options.open(path)?;
    check_log_file(&file.metadata()?)?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // file 保持句柄有效，info 为系统调用提供完整的可写缓冲区。
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(std::io::Error::other)?;
        if info.nNumberOfLinks > 1 {
            return Err(std::io::Error::other("请求日志不能是硬链接"));
        }
    }
    Ok(file)
}

fn check_log_file(metadata: &fs::Metadata) -> std::io::Result<()> {
    if !metadata.is_file() || crate::fs_util::is_symlink_or_reparse_point(metadata) {
        return Err(std::io::Error::other("请求日志必须是普通文件"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() > 1 {
            return Err(std::io::Error::other("请求日志不能是硬链接"));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(std::io::Error::other("请求日志不能是重解析点"));
        }
    }
    Ok(())
}

/// 崩溃残留的未闭合行无法解析；回退到最后一个换行处截断，避免坏行永久污染查询与文件。
fn ensure_trailing_newline(file: &mut File) -> std::io::Result<u64> {
    let len = file.metadata()?.len();
    let mut pos = len;
    let mut chunk = [0_u8; 65_536];
    while pos > 0 {
        let start = pos.saturating_sub(chunk.len() as u64);
        let count = (pos - start) as usize;
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut chunk[..count])?;
        if let Some(last_newline) = chunk[..count].iter().rposition(|&byte| byte == b'\n') {
            let keep = start + last_newline as u64 + 1;
            if keep < len {
                file.set_len(keep)?;
            }
            file.seek(SeekFrom::Start(keep))?;
            file.flush()?;
            return Ok(keep);
        }
        pos = start;
    }
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    file.flush()?;
    Ok(0)
}

fn ensure_private_sqlite_file(path: &Path) -> std::io::Result<()> {
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    options.mode(0o600);
    let _file = options.open(path)?;
    #[cfg(unix)]
    {
        let mut permissions = _file.metadata()?.permissions();
        permissions.set_mode(0o600);
        fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

fn prune_sqlite_logs(connection: &Connection, retention_ms: u64) -> rusqlite::Result<usize> {
    let cutoff = unix_timestamp_ms().saturating_sub(retention_ms);
    connection.execute(
        "DELETE FROM route_request_logs WHERE rowid IN (
            SELECT rowid FROM route_request_logs WHERE timestamp_unix_ms < ?1
            ORDER BY timestamp_unix_ms LIMIT 1000)",
        [to_i64(cutoff)],
    )
}

fn rotated_path(path: &Path, index: usize) -> PathBuf {
    let mut name = path
        .file_name()
        .map(OsString::from)
        .unwrap_or_else(|| OsString::from(NDJSON_FILE_NAME));
    name.push(format!(".{index}"));
    path.with_file_name(name)
}

fn log_file_exists(path: &Path) -> std::io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => check_log_file(&metadata).map(|()| true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
#[path = "writer_tests.rs"]
mod tests;
