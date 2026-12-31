use std::fs::File;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use tokio::sync::oneshot;

use super::super::test_support::sample_entry;
use super::super::writer::LogWriterQueue;
use super::super::{
    FirstByteSource, MAX_LOG_ERROR_BYTES, RequestBodySummary, RequestInputState, RequestProtocol,
    RequestStatus, RequestTokenUsage, RouteRequestLogQuery, RouteRequestLogStart,
    RouteRequestLogStats, SQLITE_FILE_NAME, UpstreamTransport, lock_unpoisoned,
    output_tokens_per_second, query_route_request_logs,
};
use super::{
    RouteRequestLogController, RouteRequestLogProbe, RouteRequestLogProducer,
    RouteRequestLogReconfigure, RouteRequestLogRuntime,
};
use crate::config::{RouteRequestLogBackend, RouteRequestLogConfig};

fn test_producer_with_queue(
    capacity: usize,
    sample_rate_per_million: u32,
    stats: Arc<RouteRequestLogStats>,
    session_stats: Option<Arc<crate::conversation_stats::ConversationStatsRegistry>>,
) -> (RouteRequestLogProducer, Arc<LogWriterQueue>) {
    let queue = Arc::new(LogWriterQueue::new(capacity));
    let producer = RouteRequestLogProducer {
        queue: Some(Arc::clone(&queue)),
        accepting: Arc::new(AtomicBool::new(true)),
        sample_rate_per_million,
        sample_sequence: Arc::new(AtomicU64::new(0)),
        stats,
        session_stats,
    };
    (producer, queue)
}

#[test]
fn attempt_diagnostics_are_bounded_and_never_copy_payloads() {
    use super::super::{AttemptOutcome, AttemptPhase, AttemptTrigger, MAX_RECORDED_ATTEMPTS};
    let probe = RouteRequestLogProbe::detached_test_probe();
    probe.mark_fallback("websocket_connect_failed");
    for _ in 0..MAX_RECORDED_ATTEMPTS + 5 {
        probe.begin_upstream_attempt(UpstreamTransport::HttpSse, AttemptTrigger::Initial);
        probe.record_attempt_headers(503);
    }
    probe.finish_upstream_attempt(AttemptOutcome::Failed, AttemptPhase::ResponseBody);
    let pending = lock_unpoisoned(&probe.shared.entry);
    assert_eq!(pending.upstream_attempts.len(), MAX_RECORDED_ATTEMPTS);
    assert_eq!(pending.attempts_omitted, 5);
    assert_eq!(
        pending.upstream_attempts[0].trigger,
        AttemptTrigger::TransportFallback
    );
    assert_eq!(
        pending.upstream_attempts.last().unwrap().outcome,
        AttemptOutcome::Rejected
    );
    let encoded = serde_json::to_string(&pending.upstream_attempts).unwrap();
    assert!(encoded.len() < 4_096);
    for forbidden in ["authorization", "headers", "input", "apiKey", "requestBody"] {
        assert!(!encoded.contains(forbidden));
    }
}

#[test]
fn attempts_distinguish_cancellation_timeout_and_failed_downstream_delivery() {
    use super::super::{AttemptOutcome, AttemptPhase, AttemptTrigger};
    for outcome in [AttemptOutcome::Cancelled, AttemptOutcome::TimedOut] {
        let probe = RouteRequestLogProbe::detached_test_probe();
        probe.begin_upstream_attempt(UpstreamTransport::WebSocket, AttemptTrigger::Initial);
        probe.finish_upstream_attempt(outcome, AttemptPhase::ResponseBody);
        let attempts = probe.attempts_for_test();
        assert_eq!(attempts[0].outcome, outcome);
        assert_eq!(attempts[0].status_code, None);
    }
    let probe = RouteRequestLogProbe::detached_test_probe();
    probe.begin_upstream_attempt(UpstreamTransport::HttpSse, AttemptTrigger::Initial);
    probe.observe_event(&serde_json::json!({"type":"response.completed","response":{"output":[{"text":"secret content"}]}}));
    probe.finish_upstream_attempt(AttemptOutcome::Failed, AttemptPhase::DownstreamDelivery);
    let attempts = probe.attempts_for_test();
    assert_eq!(attempts[0].outcome, AttemptOutcome::DeliveryFailed);
    assert_eq!(attempts[0].phase, AttemptPhase::DownstreamDelivery);
    assert!(
        !serde_json::to_string(&attempts)
            .unwrap()
            .contains("secret content")
    );
}

#[test]
fn cancellation_preserves_an_observed_upstream_failure() {
    use super::super::{AttemptOutcome, AttemptPhase, AttemptTrigger};
    let probe = RouteRequestLogProbe::detached_test_probe();
    probe.begin_upstream_attempt(UpstreamTransport::HttpSse, AttemptTrigger::Initial);
    probe.record_attempt_headers(200);
    probe.observe_event(
        &serde_json::json!({"type":"response.failed","response":{"status":"failed"}}),
    );
    probe.finish_upstream_attempt(AttemptOutcome::Cancelled, AttemptPhase::ResponseBody);
    let attempts = probe.attempts_for_test();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].outcome, AttemptOutcome::Failed);
    assert_eq!(attempts[0].phase, AttemptPhase::ResponseBody);
    assert!(attempts[0].duration_ms.is_some());
}

#[test]
fn statistics_only_probe_does_not_allocate_diagnostics() {
    use super::super::{AttemptTrigger, RouteDecision};
    let controller = RouteRequestLogController::with_root(PathBuf::new());
    let probe = controller
        .begin(|producer| {
            producer.begin(RouteRequestLogStart {
                request_id: "stats-only",
                started_at: Instant::now(),
                request_protocol: RequestProtocol::Http,
                request_kind: "responses",
                requested_model: "model",
                reasoning_effort: None,
                thinking_budget_tokens: None,
                codex_session_id: Some("session"),
                codex_session_is_parent: false,
            })
        })
        .unwrap();
    assert!(!probe.records_diagnostics());
    probe.record_route_decision(RouteDecision::default());
    probe.begin_upstream_attempt(UpstreamTransport::Http, AttemptTrigger::Initial);
    let pending = lock_unpoisoned(&probe.shared.entry);
    assert!(pending.route_decision.is_none());
    assert_eq!(pending.upstream_attempts.capacity(), 0);
}

#[test]
fn live_speed_updates_before_finish_and_reconciles_reported_usage() {
    let controller = RouteRequestLogController::with_root(PathBuf::new());
    let registry = controller.session_stats();
    let now = Instant::now();
    let probe = controller
        .begin(|producer| {
            producer.begin(RouteRequestLogStart {
                request_id: "live",
                started_at: now - Duration::from_secs(6),
                request_protocol: RequestProtocol::Sse,
                request_kind: "responses",
                requested_model: "model",
                reasoning_effort: None,
                thinking_budget_tokens: None,
                codex_session_id: Some("live-session"),
                codex_session_is_parent: false,
            })
        })
        .unwrap();
    probe
        .shared
        .upstream_started_at
        .set(now - Duration::from_secs(5))
        .unwrap();
    probe.shared.first_byte_micros.store(1, Ordering::Relaxed);
    probe
        .shared
        .router_pre_upstream_micros
        .store(1_000_001, Ordering::Relaxed);
    let waiting = registry.snapshot("live-session").unwrap();
    assert_eq!(waiting.speed_state, Some("waiting"));
    probe.observe_event_at(
        &serde_json::json!({"type":"response.created","response":{"usage":{"output_tokens":0}}}),
        now - Duration::from_secs(5),
    );
    assert_eq!(
        registry.snapshot("live-session").unwrap().speed_state,
        Some("waiting")
    );
    probe.observe_event_at(
        &serde_json::json!({"type":"response.output_text.delta","delta":"a".repeat(400)}),
        now - Duration::from_secs(4),
    );
    let live = registry.snapshot("live-session").unwrap();
    assert_eq!(live.in_flight, Some(1));
    assert_eq!(live.speed_scope, Some("current_request"));
    assert_eq!(live.speed_state, Some("streaming"));
    assert!(live.speed_is_estimate);
    assert!((live.output_tokens_per_second.unwrap() - 20.0).abs() < 0.1);
    assert_eq!(live.output_tokens, None);
    probe.observe_event_at(
        &serde_json::json!({"usage":{"output_tokens":120}}),
        now - Duration::from_secs(3),
    );
    assert!(!registry.snapshot("live-session").unwrap().speed_is_estimate);
    probe.observe_event_at(&serde_json::json!({"type":"response.function_call_arguments.delta","delta":"b".repeat(40)}), now - Duration::from_secs(2));
    let live = registry.snapshot("live-session").unwrap();
    assert!(live.speed_is_estimate);
    assert!((live.output_tokens_per_second.unwrap() - 26.0).abs() < 0.1);
    assert_eq!(
        lock_unpoisoned(&probe.shared.live_output).estimated_quarters,
        440
    );
    probe.observe_event_at(&serde_json::json!({"type":"response.completed","response":{"output":[{"text":"a".repeat(400)}],"usage":{"output_tokens":150}}}), now - Duration::from_secs(1));
    assert_eq!(
        lock_unpoisoned(&probe.shared.live_output).estimated_quarters,
        440
    );
    probe.finish_success();
    let finished = registry.snapshot("live-session").unwrap();
    assert_eq!(finished.in_flight, Some(0));
    assert_eq!(finished.speed_scope, Some("latest_request"));
    assert_eq!(finished.speed_state, None);
    assert!(!finished.speed_is_estimate);
    assert_eq!(finished.output_tokens, Some(150));
    probe.observe_event(&serde_json::json!({"type":"response.output_text.delta","delta":"late"}));
    assert_eq!(
        registry.snapshot("live-session").unwrap().in_flight,
        Some(0)
    );
}

#[test]
fn projected_delta_publishes_reported_usage_in_the_same_sample() {
    let controller = RouteRequestLogController::with_root(PathBuf::new());
    let now = Instant::now();
    let probe = controller
        .begin(|producer| {
            producer.begin(RouteRequestLogStart {
                request_id: "projected",
                started_at: now - Duration::from_secs(6),
                request_protocol: RequestProtocol::Sse,
                request_kind: "responses",
                requested_model: "model",
                reasoning_effort: None,
                thinking_budget_tokens: None,
                codex_session_id: Some("session"),
                codex_session_is_parent: false,
            })
        })
        .unwrap();
    probe
        .shared
        .upstream_started_at
        .set(now - Duration::from_secs(5))
        .unwrap();
    probe.shared.first_byte_micros.store(1, Ordering::Relaxed);

    let empty = serde_json::json!({"type":"response.created","usage":{"output_tokens":0}});
    probe.observe_projected(&super::extract_event_fields(&empty), 400, now);
    assert!(
        lock_unpoisoned(&probe.shared.live_output)
            .first_output_at
            .is_none()
    );
    let event = serde_json::json!({
        "type":"response.output_text.delta",
        "usage":{"output_tokens":150}
    });
    probe.observe_projected(&super::extract_event_fields(&event), 400, now);
    let sample = controller.session_stats().snapshot("session").unwrap();
    assert!(!sample.speed_is_estimate);
    assert!((sample.output_tokens_per_second.unwrap() - 30.0).abs() < 0.1);
    assert_eq!(probe.token_usage_for_test().output_tokens, Some(150));
    let progress = lock_unpoisoned(&probe.shared.live_output);
    assert_eq!(progress.estimated_quarters, 400);
    assert_eq!(progress.reported_baseline, Some((150, 400)));
}

#[test]
fn live_speed_throttles_without_losing_counts_and_handles_missing_timing() {
    let now = Instant::now();
    let mut progress = super::LiveOutputProgress::default();
    assert!(progress.observe(0, Some(0), now, None).is_none());
    let first = progress.observe(4, None, now, None).unwrap();
    assert_eq!(first.output_tokens, 1.0);
    assert_eq!(first.generation_started_at, now);
    assert!(first.is_estimate);
    assert!(
        progress
            .observe(40, None, now + Duration::from_millis(100), None)
            .is_none()
    );
    let next = progress
        .observe(40, None, now + Duration::from_millis(250), None)
        .unwrap();
    assert_eq!(next.output_tokens, 21.0);
    assert_eq!(next.generation_started_at, now);
    let reported = progress
        .observe(0, Some(30), now + Duration::from_millis(500), None)
        .unwrap();
    assert!(reported.is_estimate);
    assert_eq!(reported.output_tokens, 30.0);
    let more = progress
        .observe(40, Some(30), now + Duration::from_millis(750), None)
        .unwrap();
    assert_eq!(more.output_tokens, 40.0);
    assert!(more.is_estimate);
}

#[test]
fn live_speed_throttle_skips_session_stats_until_the_next_sample() {
    let controller = RouteRequestLogController::with_root(PathBuf::new());
    let registry = controller.session_stats();
    let now = Instant::now();
    let probe = controller
        .begin(|producer| {
            producer.begin(RouteRequestLogStart {
                request_id: "throttled-live",
                started_at: now - Duration::from_secs(6),
                request_protocol: RequestProtocol::Sse,
                request_kind: "responses",
                requested_model: "model",
                reasoning_effort: None,
                thinking_budget_tokens: None,
                codex_session_id: Some("throttled-session"),
                codex_session_is_parent: false,
            })
        })
        .unwrap();
    probe
        .shared
        .upstream_started_at
        .set(now - Duration::from_secs(5))
        .unwrap();
    probe.shared.first_byte_micros.store(1, Ordering::Relaxed);

    probe.observe_event_at(
        &serde_json::json!({"type":"response.output_text.delta","delta":"a".repeat(400)}),
        now - Duration::from_secs(4),
    );
    let first_update = registry
        .snapshot("throttled-session")
        .unwrap()
        .speed_recorded_at_unix_ms
        .unwrap();

    probe.observe_event_at(
        &serde_json::json!({"type":"response.output_text.delta","delta":"b".repeat(40)}),
        now - Duration::from_millis(3_900),
    );
    probe.observe_event_at(
        &serde_json::json!({"type":"response.function_call_arguments.delta","delta":"c".repeat(40)}),
        now - Duration::from_millis(3_800),
    );
    let throttled = registry.snapshot("throttled-session").unwrap();
    assert_eq!(
        throttled.speed_recorded_at_unix_ms,
        Some(first_update),
        "deltas inside the throttle window must not rewrite session speed"
    );
    assert_eq!(
        lock_unpoisoned(&probe.shared.live_output).estimated_quarters,
        480
    );

    probe.observe_event_at(
        &serde_json::json!({"type":"response.output_text.delta","delta":"d".repeat(40)}),
        now - Duration::from_millis(3_750),
    );
    let next_update = registry.snapshot("throttled-session").unwrap();
    assert_ne!(next_update.speed_recorded_at_unix_ms, Some(first_update));
    assert!(next_update.speed_is_estimate);
    assert!(
        next_update.output_tokens_per_second.is_some(),
        "the first delta at or beyond 250ms must publish a new sample"
    );
}

#[test]
fn last_turn_statistics_keep_multiple_completed_steps_with_logging_disabled() {
    let directory = tempfile::tempdir().unwrap();
    let controller = RouteRequestLogController::with_root(directory.path().to_path_buf());
    let registry = controller.session_stats();
    let now = Instant::now();
    for (id, output, generation) in [("a", 100, 1000), ("b", 600, 3000)] {
        let probe = controller
            .begin(|producer| {
                producer.begin(RouteRequestLogStart {
                    request_id: id,
                    started_at: now - Duration::from_millis(generation + 300),
                    request_protocol: RequestProtocol::Sse,
                    request_kind: "responses",
                    requested_model: "model",
                    reasoning_effort: None,
                    thinking_budget_tokens: None,
                    codex_session_id: Some("disabled-session"),
                    codex_session_is_parent: false,
                })
            })
            .unwrap();
        assert!(probe.shared.producer.queue.is_none());
        probe
            .shared
            .router_pre_upstream_micros
            .store(100_001, Ordering::Relaxed);
        probe
            .shared
            .first_byte_micros
            .store(200_001, Ordering::Relaxed);
        probe.observe_event(&serde_json::json!({"type":"response.completed","response":{"usage":{"output_tokens":output}}}));
        probe.finish_success();
    }
    // 第一次查询在两个请求结束后，摘要仍可按原生轮边界恢复。
    let mut turn = crate::conversation_stats::LastTurnStatsSnapshot::default();
    turn.id = "turn".into();
    turn.started_at_unix_ms = Some(super::unix_timestamp_ms_at(now - Duration::from_secs(10)));
    turn.status = "running";
    let result = registry
        .snapshot_with_turn("disabled-session", Some(turn))
        .unwrap()
        .last_turn
        .unwrap();
    assert_eq!(result.step_count, Some(2));
    assert!((result.average_output_tokens_per_second.unwrap() - 175.0).abs() < 1.0);
    assert_eq!(result.coverage, "runtime");
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
}

#[test]
fn live_speed_ignores_parent_and_compaction_and_cancelled_requests() {
    let controller = RouteRequestLogController::with_root(PathBuf::new());
    let registry = controller.session_stats();
    for (id, kind, parent) in [
        ("own", "responses", false),
        ("parent", "responses", true),
        ("compact", "responses_compact", false),
    ] {
        let probe = controller
            .begin(|producer| {
                producer.begin(RouteRequestLogStart {
                    request_id: id,
                    started_at: Instant::now(),
                    request_protocol: RequestProtocol::WebSocket,
                    request_kind: kind,
                    requested_model: "model",
                    reasoning_effort: None,
                    thinking_budget_tokens: None,
                    codex_session_id: Some(id),
                    codex_session_is_parent: parent,
                })
            })
            .unwrap();
        probe.observe_event(
            &serde_json::json!({"type":"response.reasoning_summary_text.delta","delta":"thinking"}),
        );
        if id == "own" {
            let live = registry.snapshot(id).unwrap();
            assert_eq!(live.in_flight, Some(1));
            assert_eq!(live.speed_state, Some("streaming"));
            assert_eq!(live.output_tokens_per_second, None);
        } else {
            assert!(registry.snapshot(id).is_none());
        }
        probe.finish_cancelled();
        let snapshot = registry.snapshot(id).unwrap();
        assert_eq!(snapshot.in_flight, Some(0));
        assert_eq!(snapshot.speed_state, None);
        assert_eq!(snapshot.output_tokens_per_second, None);
    }
}

#[test]
fn live_speed_and_usage_survive_log_sampling_without_writing_unsampled_requests() {
    let registry = Arc::new(crate::conversation_stats::ConversationStatsRegistry::default());
    let stats = Arc::new(RouteRequestLogStats::default());
    let (producer, queue) =
        test_producer_with_queue(2, 1, Arc::clone(&stats), Some(Arc::clone(&registry)));
    let now = Instant::now();
    let probe = producer
        .begin(RouteRequestLogStart {
            request_id: "unsampled",
            started_at: now - Duration::from_secs(3),
            request_protocol: RequestProtocol::Sse,
            request_kind: "responses",
            requested_model: "model",
            reasoning_effort: None,
            thinking_budget_tokens: None,
            codex_session_id: Some("unsampled-session"),
            codex_session_is_parent: false,
        })
        .expect("unsampled session still receives a statistics probe");
    assert_eq!(stats.sampled_out.load(Ordering::Relaxed), 1);
    assert!(probe.shared.producer.queue.is_none());
    probe.observe_event_at(
        &serde_json::json!({"type":"response.output_text.delta","delta":"a".repeat(400)}),
        now - Duration::from_secs(1),
    );
    let live = registry.snapshot("unsampled-session").unwrap();
    assert_eq!(live.in_flight, Some(1));
    assert!(live.output_tokens_per_second.unwrap() > 90.0);
    probe.observe_event(&serde_json::json!({"type":"response.completed","response":{"usage":{"output_tokens":150}}}));
    probe.finish_success();
    let complete = registry.snapshot("unsampled-session").unwrap();
    assert_eq!(complete.in_flight, Some(0));
    assert_eq!(complete.output_tokens, Some(150));
    assert_eq!(complete.requests, Some(1));
    assert!(queue.try_pop().is_none());
    assert_eq!(stats.accepted.load(Ordering::Relaxed), 0);
}

#[test]
fn billing_tiers_preserve_request_and_actual_fallback() {
    let probe = RouteRequestLogProbe::detached_test_probe();
    assert_eq!(lock_unpoisoned(&probe.shared.entry).service_tier, None);
    probe.set_requested_service_tier(Some("priority"));
    probe.observe_event(
        &serde_json::json!({"type":"response.created","response":{"service_tier":"fast"}}),
    );
    assert_eq!(
        lock_unpoisoned(&probe.shared.entry).service_tier.as_deref(),
        Some("fast")
    );
    probe.observe_response(
        200,
        &serde_json::json!({"service_tier":"default", "usage": {
            "input_tokens": 2000, "input_tokens_details": {"cache_write_tokens": 1500},
            "cache_creation_input_tokens": 999
        }}),
    );
    let entry = lock_unpoisoned(&probe.shared.entry);
    assert_eq!(entry.requested_service_tier.as_deref(), Some("priority"));
    assert_eq!(entry.service_tier.as_deref(), Some("default"));
    assert_eq!(entry.token_usage.cache_creation_input_tokens, Some(1500));
}

#[test]
fn request_body_summary_classifies_input_shape() {
    let absent =
        RequestBodySummary::from_responses_body(&serde_json::json!({"model": "m"}), Some(64));
    assert_eq!(absent.input_state, RequestInputState::Absent);
    assert_eq!(absent.input_items, 0);
    assert!(!absent.has_previous_response_id);
    let null = RequestBodySummary::from_responses_body(&serde_json::json!({"input": null}), None);
    assert_eq!(null.input_state, RequestInputState::Null);
    assert_eq!(null.bytes, None);
    // 空数组正是上游报错 Input items array must not be empty 的形态，
    // 必须能和正常输入区分开。
    let empty =
        RequestBodySummary::from_responses_body(&serde_json::json!({"input": []}), Some(128));
    assert_eq!(empty.input_state, RequestInputState::Array);
    assert_eq!(empty.input_items, 0);
    let items = RequestBodySummary::from_responses_body(
        &serde_json::json!({
            "input": [{"role": "user"}, {"role": "user"}],
            "previous_response_id": "resp_1"
        }),
        Some(256),
    );
    assert_eq!(items.input_state, RequestInputState::Array);
    assert_eq!(items.input_items, 2);
    assert!(items.has_previous_response_id);
    assert_eq!(items.bytes, Some(256));
}

#[test]
fn raw_upstream_model_outranks_the_relayed_downstream_model() {
    let probe = RouteRequestLogProbe::detached_test_probe();
    probe.observe_event(&serde_json::json!({
        "type": "response.completed",
        "response": {"model": "provider-model", "status": "completed"},
    }));
    assert_eq!(
        probe.upstream_response_model_for_test().as_deref(),
        Some("provider-model")
    );
    probe.observe_upstream_response_model("deepseek/deepseek-v4.1-flash");
    assert_eq!(
        probe.upstream_response_model_for_test().as_deref(),
        Some("deepseek/deepseek-v4.1-flash")
    );
}

#[test]
fn invalid_final_usage_cannot_reuse_previous_counts_or_saturate_in_sqlite() {
    for usage in [
        serde_json::json!({"input_tokens":4,"output_tokens":-1}),
        serde_json::json!({"input_tokens":1.5}),
        serde_json::json!({"total_tokens":"12"}),
        serde_json::json!({"total_tokens":u64::MAX}),
        serde_json::json!({"input_tokens":i64::MAX,"output_tokens":1}),
    ] {
        let probe = RouteRequestLogProbe::detached_test_probe();
        probe.observe_event(&serde_json::json!({"usage":{"input_tokens":1,"output_tokens":0}}));
        probe.observe_event(
            &serde_json::json!({"type":"response.completed","response":{"usage":usage}}),
        );
        assert!(!probe.token_usage_for_test().reported());
        let (status, _, reason) = probe.projected_metadata_for_test();
        assert_eq!(status.as_deref(), Some("succeeded"));
        assert_eq!(reason.as_deref(), Some("invalid_token_usage"));
    }
}

#[test]
fn metadata_only_usage_does_not_replace_an_explicit_total() {
    let probe = RouteRequestLogProbe::detached_test_probe();
    probe.observe_event(
        &serde_json::json!({"usage":{"input_tokens":8,"output_tokens":2,"total_tokens":13}}),
    );
    probe.observe_event(
        &serde_json::json!({"usage":{"output_tokens_details":{"reasoning_tokens":2}}}),
    );
    let usage = probe.token_usage_for_test();
    assert_eq!(usage.total_tokens, Some(13));
    assert_eq!(usage.reasoning_output_tokens, Some(2));
    probe.observe_event(&serde_json::json!({"usage":{"output_tokens":7}}));
    assert_eq!(probe.token_usage_for_test().total_tokens, Some(15));
}

#[test]
fn extracts_responses_usage_and_terminal_status() {
    let value = serde_json::json!({
        "type":"response.completed",
        "response":{
            "status":"completed",
            "usage":{
                "input_tokens":10,
                "output_tokens":5,
                "total_tokens":15,
                "input_tokens_details":{"cached_tokens":2},
                "output_tokens_details":{"reasoning_tokens":1}
            }
        }
    });
    let probe = RouteRequestLogProbe::detached_test_probe();
    probe.observe_event(&value);
    let usage = probe.token_usage_for_test();
    assert_eq!(
        lock_unpoisoned(&probe.shared.entry).status,
        Some(RequestStatus::Succeeded)
    );
    assert_eq!(usage.input_tokens, Some(10));
    assert_eq!(usage.output_tokens, Some(5));
    assert_eq!(usage.cached_input_tokens, Some(2));
    assert_eq!(usage.reasoning_output_tokens, Some(1));
    assert_eq!(usage.total_tokens, Some(15));
}

#[test]
fn protocol_enum_wire_values_are_backend_independent() {
    assert_eq!(
        serde_json::to_string(&RequestProtocol::Http).unwrap(),
        "\"http\""
    );
    assert_eq!(
        serde_json::to_string(&RequestProtocol::Sse).unwrap(),
        "\"sse\""
    );
    assert_eq!(
        serde_json::to_string(&RequestProtocol::WebSocket).unwrap(),
        "\"ws\""
    );
    assert_eq!(RequestProtocol::WebSocket.as_str(), "ws");
    assert_eq!(
        serde_json::to_string(&UpstreamTransport::WebSocket).unwrap(),
        "\"ws\""
    );
    assert_eq!(UpstreamTransport::WebSocket.as_str(), "ws");
}

#[test]
fn optional_timing_fields_preserve_ttft_wire_compatibility() {
    let mut entry = sample_entry("timing");
    entry.router_pre_upstream_ms = None;
    entry.upstream_first_byte_ms = None;
    entry.downstream_first_content_ms = None;

    let value = serde_json::to_value(&entry).unwrap();
    assert_eq!(value["ttftMs"], 12);
    assert!(value.get("routerPreUpstreamMs").is_none());
    assert!(value.get("upstreamFirstByteMs").is_none());
    assert!(value.get("downstreamFirstContentMs").is_none());
}

#[test]
fn output_speed_requires_the_shared_thresholds_and_a_generation_window() {
    assert_eq!(
        output_tokens_per_second(Some(100), 1_000, Some(50), Some(150)),
        Some(125.0)
    );
    assert_eq!(
        output_tokens_per_second(Some(100), 1_000, None, Some(200)),
        None
    );
    assert_eq!(
        output_tokens_per_second(Some(100), 1_000, Some(0), None),
        None
    );
    assert_eq!(
        output_tokens_per_second(Some(100), 200, Some(50), Some(150)),
        None
    );
    assert_eq!(
        output_tokens_per_second(Some(100), 100, Some(50), Some(150)),
        None
    );
    assert_eq!(
        output_tokens_per_second(Some(100), u64::MAX, Some(u64::MAX), Some(1)),
        None
    );
    // 输出或生成窗口任意一项低于门槛都不计速度，避免短回复失真。
    assert_eq!(
        output_tokens_per_second(Some(99), 10_000, Some(0), Some(0)),
        None
    );
    assert_eq!(
        output_tokens_per_second(Some(1_000), 299, Some(50), Some(150)),
        None
    );
    assert_eq!(
        output_tokens_per_second(Some(1_000), 300, Some(50), Some(150)),
        Some(10_000.0)
    );
    assert_eq!(
        output_tokens_per_second(Some(0), 1_000, Some(50), Some(150)),
        None
    );
    assert_eq!(
        output_tokens_per_second(None, 1_000, Some(50), Some(150)),
        None
    );
}

#[test]
fn disabled_runtime_creates_no_queue_or_thread() {
    let config = RouteRequestLogConfig::default();
    let directory = tempfile::tempdir().unwrap();
    assert!(
        RouteRequestLogRuntime::start_at(&config, directory.path().to_path_buf(), Arc::default())
            .unwrap()
            .is_none()
    );
}

#[test]
fn disabled_controller_evaluates_start_but_skips_sessionless_requests() {
    let controller = RouteRequestLogController::with_root(PathBuf::new());
    let evaluated = AtomicBool::new(false);
    // 落盘关闭时仍走会话统计 producer：闭包会求值，但无会话标识的请求
    // 依旧短路，不产生 probe 开销。
    let probe = controller.begin(|producer| {
        evaluated.store(true, Ordering::Relaxed);
        producer.begin(RouteRequestLogStart {
            request_id: "disabled",
            started_at: Instant::now(),
            request_protocol: RequestProtocol::Http,
            request_kind: "responses",
            requested_model: "model",
            reasoning_effort: None,
            thinking_budget_tokens: None,
            codex_session_id: None,
            codex_session_is_parent: false,
        })
    });
    assert!(probe.is_none());
    assert!(evaluated.load(Ordering::Relaxed));

    let session_probe = controller.begin(|producer| {
        producer.begin(RouteRequestLogStart {
            request_id: "stats-only",
            started_at: Instant::now(),
            request_protocol: RequestProtocol::Http,
            request_kind: "responses",
            requested_model: "model",
            reasoning_effort: None,
            thinking_budget_tokens: None,
            codex_session_id: Some("thread-stats"),
            codex_session_is_parent: false,
        })
    });
    assert!(session_probe.is_some());
}

#[tokio::test]
async fn controller_hot_enable_writes_and_disable_flushes_without_restart() {
    let directory = tempfile::tempdir().unwrap();
    let controller = RouteRequestLogController::with_root(directory.path().to_path_buf());
    let config = RouteRequestLogConfig {
        enabled: true,
        backend: RouteRequestLogBackend::Sqlite,
        // 为 CI 上的 SQLite 落盘留出时间，超时行为由独立测试覆盖。
        shutdown_flush_timeout_ms: 10_000,
        ..RouteRequestLogConfig::default()
    };
    assert_eq!(
        controller.reconfigure(&config).await.unwrap(),
        RouteRequestLogReconfigure::Enabled
    );
    let probe = controller
        .begin(|producer| {
            producer.begin(RouteRequestLogStart {
                request_id: "hot-enable",
                started_at: Instant::now(),
                request_protocol: RequestProtocol::Http,
                request_kind: "responses",
                requested_model: "model",
                reasoning_effort: None,
                thinking_budget_tokens: None,
                codex_session_id: None,
                codex_session_is_parent: false,
            })
        })
        .unwrap();
    probe.finish_success();

    let disabled = RouteRequestLogConfig::default();
    assert_eq!(
        controller.reconfigure(&disabled).await.unwrap(),
        RouteRequestLogReconfigure::Disabled
    );
    // 落盘停掉后 begin 仍落到纯统计 producer：闭包会执行，但无会话标识的
    // 请求依旧拿不到 probe，也不会写进 SQLite。
    assert!(
        controller
            .begin(|producer| producer.begin(RouteRequestLogStart {
                request_id: "after-disable",
                started_at: Instant::now(),
                request_protocol: RequestProtocol::Http,
                request_kind: "responses",
                requested_model: "model",
                reasoning_effort: None,
                thinking_budget_tokens: None,
                codex_session_id: None,
                codex_session_is_parent: false,
            }))
            .is_none()
    );
    let connection = Connection::open(directory.path().join(SQLITE_FILE_NAME)).unwrap();
    let count: i64 = connection
        .query_row("SELECT COUNT(*) FROM route_request_logs", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn controller_clear_restarts_enabled_writer_and_accepts_new_entries() {
    let directory = tempfile::tempdir().unwrap();
    let controller = RouteRequestLogController::with_root(directory.path().to_path_buf());
    let config = RouteRequestLogConfig {
        enabled: true,
        backend: RouteRequestLogBackend::Sqlite,
        // Allow slow CI disk I/O; shutdown deadlines have separate coverage.
        shutdown_flush_timeout_ms: 10_000,
        ..RouteRequestLogConfig::default()
    };
    controller.reconfigure(&config).await.unwrap();
    controller
        .active
        .load_full()
        .unwrap()
        .submit(sample_entry("before-clear"));

    let cleared = controller.clear().await;

    assert_eq!(cleared.status, "ok", "{cleared:#?}");
    assert!(cleared.recording_active);
    assert!(cleared.recording_restarted);
    let empty = query_route_request_logs(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery::default(),
    )
    .unwrap();
    assert_eq!(empty.total, 0);

    controller
        .active
        .load_full()
        .unwrap()
        .submit(sample_entry("after-clear"));
    controller.stop().await;
    let after = query_route_request_logs(
        directory.path(),
        RouteRequestLogBackend::Sqlite,
        RouteRequestLogQuery::default(),
    )
    .unwrap();
    assert_eq!(after.total, 1);
    assert_eq!(after.items[0].request_id, "after-clear");
}

#[tokio::test]
async fn long_probe_does_not_block_controller_disable() {
    // 用 NDJSON 检查短时限，同时覆盖 SQLite 关闭时需要同步磁盘的情况。
    check_disable_with_live_probe(RouteRequestLogBackend::Ndjson, 250).await;
    check_disable_with_live_probe(RouteRequestLogBackend::Sqlite, 10_000).await;
}

async fn check_disable_with_live_probe(
    backend: RouteRequestLogBackend,
    shutdown_flush_timeout_ms: u64,
) {
    let directory = tempfile::tempdir().unwrap();
    let controller = RouteRequestLogController::with_root(directory.path().to_path_buf());
    let config = RouteRequestLogConfig {
        enabled: true,
        backend,
        shutdown_flush_timeout_ms,
        ..RouteRequestLogConfig::default()
    };
    controller.reconfigure(&config).await.unwrap();
    let probe = controller
        .begin(|producer| {
            producer.begin(RouteRequestLogStart {
                request_id: "long-probe",
                started_at: Instant::now(),
                request_protocol: RequestProtocol::WebSocket,
                request_kind: "responses",
                requested_model: "model",
                reasoning_effort: None,
                thinking_budget_tokens: None,
                codex_session_id: None,
                codex_session_is_parent: false,
            })
        })
        .unwrap();

    tokio::time::timeout(
        Duration::from_millis(shutdown_flush_timeout_ms + 250),
        controller.reconfigure(&RouteRequestLogConfig::default()),
    )
    .await
    .expect("long-lived probe blocked logger shutdown")
    .unwrap();
    probe.finish_success();
}

#[tokio::test]
async fn failed_sink_readiness_never_publishes_a_producer() {
    let directory = tempfile::tempdir().unwrap();
    let invalid_root = directory.path().join("not-a-directory");
    File::create(&invalid_root).unwrap();
    let controller = RouteRequestLogController::with_root(invalid_root);
    let config = RouteRequestLogConfig {
        enabled: true,
        backend: RouteRequestLogBackend::Sqlite,
        ..RouteRequestLogConfig::default()
    };
    assert!(controller.reconfigure(&config).await.is_err());
    // sink 启动失败不发布落盘 producer；会话统计 producer 仍兜底，但同样
    // 只接受带会话标识的请求。
    assert!(
        controller
            .begin(|producer| producer.begin(RouteRequestLogStart {
                request_id: "unpublished",
                started_at: Instant::now(),
                request_protocol: RequestProtocol::Http,
                request_kind: "responses",
                requested_model: "model",
                reasoning_effort: None,
                thinking_budget_tokens: None,
                codex_session_id: None,
                codex_session_is_parent: false,
            }))
            .is_none()
    );
}

#[test]
fn closed_queue_rejects_a_producer_with_a_stale_accepting_flag() {
    let stats = Arc::new(RouteRequestLogStats::default());
    let (producer, queue) = test_producer_with_queue(1, 1_000_000, Arc::clone(&stats), None);
    queue.request_shutdown();
    producer.submit(sample_entry("after-shutdown"));
    assert_eq!(stats.accepted.load(Ordering::Relaxed), 0);
    assert_eq!(stats.dropped_closed.load(Ordering::Relaxed), 1);
    assert!(!producer.accepting.load(Ordering::Relaxed));
    assert!(queue.try_pop().is_none());
}

#[test]
fn full_queue_drops_without_backpressure_and_counts_the_drop() {
    let stats = Arc::new(RouteRequestLogStats::default());
    let (producer, _queue) = test_producer_with_queue(1, 1_000_000, Arc::clone(&stats), None);
    producer.submit(sample_entry("one"));
    producer.submit(sample_entry("two"));
    assert_eq!(stats.accepted.load(Ordering::Relaxed), 1);
    assert_eq!(stats.dropped_full.load(Ordering::Relaxed), 1);
}

#[test]
fn probe_submits_exactly_once_with_timing_and_usage() {
    let stats = Arc::new(RouteRequestLogStats::default());
    let (producer, queue) = test_producer_with_queue(4, 1_000_000, stats, None);
    let probe = producer
        .begin(RouteRequestLogStart {
            request_id: "request-one",
            started_at: Instant::now(),
            request_protocol: RequestProtocol::Sse,
            request_kind: "responses",
            requested_model: "alias/model",
            reasoning_effort: Some("high"),
            thinking_budget_tokens: Some(4_096),
            codex_session_id: Some("thread-one"),
            codex_session_is_parent: false,
        })
        .unwrap();
    probe.resolve_route(
        "provider-a",
        "Provider A",
        Some("account-a"),
        "alias/model",
        "model",
        "api.example.com",
        "OpenAI Responses",
        "Responses passthrough",
        false,
    );
    use super::super::{AttemptOutcome, AttemptTrigger, RouteDecision, RouteDecisionReason};
    probe.record_route_decision(RouteDecision {
        settings_revision: 42,
        reason: RouteDecisionReason::ExplicitAlias,
        candidate_count: 1,
        ..Default::default()
    });
    probe.begin_upstream_attempt(UpstreamTransport::HttpSse, AttemptTrigger::Initial);
    probe.record_attempt_headers(400);
    probe.begin_upstream_attempt(UpstreamTransport::HttpSse, AttemptTrigger::ReasoningRepair);
    probe.record_attempt_headers(200);
    probe.mark_first_upstream_data(FirstByteSource::UpstreamHttpBody);
    probe.mark_first_downstream_content();
    let original_error = format!("{}末尾", "错".repeat(MAX_LOG_ERROR_BYTES / 3));
    probe.mark_upstream_error_summary(&original_error);
    probe.mark_upstream_error_summary("later classification must not replace the original");
    probe.observe_event(&serde_json::json!({
        "type":"response.completed",
        "response":{"usage":{"input_tokens":10,"output_tokens":5,"total_tokens":15}}
    }));
    probe.finish_success();
    probe.finish_cancelled();

    let queued = queue.try_pop().unwrap();
    assert_eq!(queued.entry.request_id, "request-one");
    assert_eq!(queued.entry.status, RequestStatus::Succeeded);
    assert_eq!(queued.entry.route_decision.unwrap().settings_revision, 42);
    assert_eq!(queued.entry.upstream_attempts.len(), 2);
    assert_eq!(
        queued.entry.upstream_attempts[0].outcome,
        AttemptOutcome::Rejected
    );
    assert_eq!(queued.entry.upstream_attempts[0].status_code, Some(400));
    assert_eq!(
        queued.entry.upstream_attempts[1].outcome,
        AttemptOutcome::Succeeded
    );
    assert_eq!(
        queued.entry.upstream_attempts[1].trigger,
        AttemptTrigger::ReasoningRepair
    );
    assert!(queued.entry.ttft_ms.is_some());
    assert!(queued.entry.router_pre_upstream_ms.is_some());
    assert_eq!(queued.entry.upstream_first_byte_ms, queued.entry.ttft_ms);
    assert!(queued.entry.downstream_first_content_ms.is_some());
    assert_eq!(queued.entry.token_usage.total_tokens, Some(15));
    assert_eq!(queued.entry.codex_session_id.as_deref(), Some("thread-one"));
    assert!(!queued.entry.codex_session_is_parent);
    assert_eq!(
        queued.entry.official_account_id.as_deref(),
        Some("account-a")
    );
    assert_eq!(
        queued.entry.upstream_error_summary.as_deref(),
        Some(
            format!(
                "{}\n[错误内容达到记录上限，内容可能不完整]",
                "错".repeat(MAX_LOG_ERROR_BYTES / 3),
            )
            .as_str()
        )
    );
    assert!(queue.try_pop().is_none());
}

#[test]
fn concurrent_terminal_finish_submits_at_most_once() {
    let (producer, queue) = test_producer_with_queue(
        4,
        1_000_000,
        Arc::new(RouteRequestLogStats::default()),
        None,
    );
    let probe = producer
        .begin(RouteRequestLogStart {
            request_id: "concurrent-finish",
            started_at: Instant::now(),
            request_protocol: RequestProtocol::Sse,
            request_kind: "responses",
            requested_model: "model",
            reasoning_effort: None,
            thinking_budget_tokens: None,
            codex_session_id: None,
            codex_session_is_parent: false,
        })
        .unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        for index in 0..8 {
            let probe = probe.clone();
            let done_tx = done_tx.clone();
            scope.spawn(move || {
                match index % 3 {
                    0 => probe.finish_success(),
                    1 => probe.finish_failed(),
                    _ => probe.finish_cancelled(),
                }
                done_tx.send(()).unwrap();
            });
        }
    });
    drop(done_tx);
    for _ in 0..8 {
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("concurrent finish must not deadlock");
    }
    let entry = queue
        .try_pop()
        .expect("exactly one terminal entry must be submitted")
        .entry;
    assert!(matches!(
        entry.status,
        RequestStatus::Succeeded | RequestStatus::Failed | RequestStatus::Cancelled
    ));
    assert!(queue.try_pop().is_none());
}

#[test]
fn retry_attempt_isolates_usage_from_failed_attempt() {
    use super::super::AttemptTrigger;
    let (producer, queue) = test_producer_with_queue(
        4,
        1_000_000,
        Arc::new(RouteRequestLogStats::default()),
        None,
    );
    let probe = producer
        .begin(RouteRequestLogStart {
            request_id: "retry-usage-isolation",
            started_at: Instant::now(),
            request_protocol: RequestProtocol::Sse,
            request_kind: "responses",
            requested_model: "model",
            reasoning_effort: None,
            thinking_budget_tokens: None,
            codex_session_id: None,
            codex_session_is_parent: false,
        })
        .unwrap();
    probe.begin_upstream_attempt(UpstreamTransport::HttpSse, AttemptTrigger::Initial);
    probe.observe_event_at(
        &serde_json::json!({
            "type": "response.completed",
            "response": {
                "usage": {
                    "input_tokens": 100,
                    "output_tokens": 50,
                    "total_tokens": 150,
                    "input_tokens_details": {"cached_tokens": 80}
                }
            }
        }),
        Instant::now(),
    );
    assert_eq!(probe.token_usage_for_test().total_tokens, Some(150));

    probe.begin_upstream_attempt(UpstreamTransport::HttpSse, AttemptTrigger::PluginRetry);
    assert_eq!(probe.token_usage_for_test(), RequestTokenUsage::default());
    assert_eq!(probe.projected_metadata_for_test().2, None);

    probe.observe_event_at(
        &serde_json::json!({
            "type": "response.completed",
            "response": {"usage": {"input_tokens": "corrupted"}}
        }),
        Instant::now(),
    );
    assert_eq!(
        probe.projected_metadata_for_test().2.as_deref(),
        Some("invalid_token_usage")
    );

    probe.begin_upstream_attempt(UpstreamTransport::HttpSse, AttemptTrigger::PluginRetry);
    assert_eq!(
        probe.projected_metadata_for_test().2,
        None,
        "retry must clear previous attempt usage failure reason"
    );
    probe.observe_event_at(
        &serde_json::json!({
            "type": "response.completed",
            "response": {"usage": {"input_tokens": 10, "output_tokens": 7}}
        }),
        Instant::now(),
    );
    probe.finish_success();
    let entry = queue.try_pop().unwrap().entry;
    assert_eq!(entry.token_usage.input_tokens, Some(10));
    assert_eq!(entry.token_usage.output_tokens, Some(7));
    assert_eq!(entry.token_usage.total_tokens, Some(17));
    assert_eq!(entry.token_usage.cached_input_tokens, None);
    assert_eq!(entry.usage_unavailable_reason, None);
    assert_eq!(
        probe
            .shared
            .producer
            .stats
            .observer_panics
            .load(Ordering::Relaxed),
        0
    );
}

#[test]
fn usage_overflow_and_invalid_detail_reset_atomically_without_partial_state() {
    let probe = RouteRequestLogProbe::detached_test_probe();
    let at = Instant::now();
    let observe = |body: serde_json::Value| probe.observe_event_at(&body, at);
    let assert_clean_usage = || {
        let usage = probe.token_usage_for_test();
        assert_eq!(
            usage,
            RequestTokenUsage::default(),
            "no partial fields survive invalid usage"
        );
        assert_eq!(
            probe.projected_metadata_for_test().2.as_deref(),
            Some("invalid_token_usage")
        );
    };

    observe(serde_json::json!({"usage": {"input_tokens": 10, "output_tokens": 5}}));
    assert_eq!(probe.token_usage_for_test().total_tokens, Some(15));

    // i64::MAX + 1 计算 total_tokens 时 checked_add 溢出：必须整体回滚，不能留下半合并的 input_tokens。
    observe(serde_json::json!({
        "type": "response.completed",
        "response": {"usage": {"input_tokens": i64::MAX, "output_tokens": 1}}
    }));
    assert_clean_usage();

    // 负数缓存明细与非整数 count 不能被静默丢弃。
    for bad in [
        serde_json::json!({"input_tokens": 20, "input_tokens_details": {"cached_tokens": -3}}),
        serde_json::json!({"input_tokens": 20, "output_tokens": 1.5}),
        serde_json::json!({"input_tokens": u64::MAX, "output_tokens": 1}),
        serde_json::json!({"input_tokens": 5, "prompt_tokens_details": []}),
    ] {
        observe(serde_json::json!({"usage": bad}));
        assert_clean_usage();
    }

    // 未知扩展字段即使携带对象/字符串也不能误判为 usage 损坏，合法重发后清除失败原因。
    observe(serde_json::json!({
        "usage": {
            "input_tokens": 7,
            "output_tokens": 3,
            "cost": {"currency": "USD", "amount": 0.01},
            "audio_tokens": null
        }
    }));
    let usage = probe.token_usage_for_test();
    assert_eq!(usage.input_tokens, Some(7));
    assert_eq!(usage.total_tokens, Some(10));
    assert_eq!(probe.projected_metadata_for_test().2, None);
    assert_eq!(
        probe
            .shared
            .producer
            .stats
            .observer_panics
            .load(Ordering::Relaxed),
        0
    );
}

#[test]
fn concurrent_observe_attempts_and_finish_never_panic_or_lose_accounting() {
    use super::super::AttemptTrigger;
    let stats = Arc::new(RouteRequestLogStats::default());
    let (producer, queue) = test_producer_with_queue(8, 1_000_000, Arc::clone(&stats), None);
    let probe = producer
        .begin(RouteRequestLogStart {
            request_id: "chaos-concurrency",
            started_at: Instant::now(),
            request_protocol: RequestProtocol::Sse,
            request_kind: "responses",
            requested_model: "model",
            reasoning_effort: None,
            thinking_budget_tokens: None,
            codex_session_id: None,
            codex_session_is_parent: false,
        })
        .unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        for worker in 0..8 {
            let probe = probe.clone();
            let done_tx = done_tx.clone();
            scope.spawn(move || {
                for round in 0..200_u64 {
                    match worker % 4 {
                        0 => {
                            probe.begin_upstream_attempt(
                                UpstreamTransport::HttpSse,
                                AttemptTrigger::PluginRetry,
                            );
                        }
                        1 => probe.observe_event_at(
                            &serde_json::json!({
                                "type": "response.output_text.delta",
                                "delta": format!("chunk-{worker}-{round}-中😀"),
                                "response": {"usage": {"input_tokens": round, "output_tokens": round + 1}}
                            }),
                            Instant::now(),
                        ),
                        2 => probe.observe_event_at(
                            &serde_json::json!({
                                "type": "response.completed",
                                "response": {
                                    "model": format!("upstream-{worker}"),
                                    "usage": {"input_tokens": round, "output_tokens": round, "total_tokens": 2 * round}
                                }
                            }),
                            Instant::now(),
                        ),
                        _ => probe.mark_first_downstream_content_at(Instant::now()),
                    }
                    if round % 40 == 39 {
                        match worker % 3 {
                            0 => probe.finish_success(),
                            1 => probe.finish_failed(),
                            _ => probe.finish_cancelled(),
                        }
                    }
                }
                done_tx.send(()).unwrap();
            });
        }
    });
    drop(done_tx);
    for _ in 0..8 {
        done_rx
            .recv_timeout(Duration::from_secs(15))
            .expect("concurrent observe/finish stress deadlocked");
    }
    probe.finish_success();
    let first = queue.try_pop();
    assert!(first.is_some(), "terminal finish must submit one entry");
    assert!(
        queue.try_pop().is_none(),
        "at most one entry may ever be submitted"
    );
    assert_eq!(stats.observer_panics.load(Ordering::Relaxed), 0);
}

#[test]
fn synthetic_response_created_does_not_set_ttft() {
    let (producer, queue) = test_producer_with_queue(
        1,
        1_000_000,
        Arc::new(RouteRequestLogStats::default()),
        None,
    );
    let probe = producer
        .begin(RouteRequestLogStart {
            request_id: "synthetic-created",
            started_at: Instant::now(),
            request_protocol: RequestProtocol::WebSocket,
            request_kind: "responses",
            requested_model: "model",
            reasoning_effort: None,
            thinking_budget_tokens: None,
            codex_session_id: None,
            codex_session_is_parent: false,
        })
        .unwrap();
    probe.mark_upstream_send(UpstreamTransport::WebSocket);
    probe.observe_event(&serde_json::json!({"type":"response.created"}));
    probe.finish_success();

    let entry = queue.try_pop().unwrap().entry;
    assert_eq!(entry.ttft_ms, None);
    assert_eq!(entry.status_code, Some(200));
}

#[test]
fn retry_updates_effective_transport_without_resetting_ttft_origin() {
    let (producer, queue) = test_producer_with_queue(
        1,
        1_000_000,
        Arc::new(RouteRequestLogStats::default()),
        None,
    );
    let probe = producer
        .begin(RouteRequestLogStart {
            request_id: "transport-fallback",
            started_at: Instant::now(),
            request_protocol: RequestProtocol::Sse,
            request_kind: "responses",
            requested_model: "model",
            reasoning_effort: None,
            thinking_budget_tokens: None,
            codex_session_id: None,
            codex_session_is_parent: false,
        })
        .unwrap();
    probe.mark_upstream_send(UpstreamTransport::HttpSse);
    let original_start = *probe.shared.upstream_started_at.get().unwrap();
    probe.mark_upstream_send(UpstreamTransport::Http);
    assert_eq!(
        *probe.shared.upstream_started_at.get().unwrap(),
        original_start
    );
    probe.finish_success();

    let entry = queue.try_pop().unwrap().entry;
    assert_eq!(entry.upstream_transport, Some(UpstreamTransport::Http));
    assert_eq!(entry.status_code, Some(200));
}

#[test]
fn retry_measures_first_byte_from_the_attempt_that_answers() {
    use super::super::AttemptTrigger;

    let (producer, queue) = test_producer_with_queue(
        1,
        1_000_000,
        Arc::new(RouteRequestLogStats::default()),
        None,
    );
    let probe = producer
        .begin(RouteRequestLogStart {
            request_id: "first-byte-after-retry",
            started_at: Instant::now(),
            request_protocol: RequestProtocol::Sse,
            request_kind: "responses",
            requested_model: "model",
            reasoning_effort: None,
            thinking_budget_tokens: None,
            codex_session_id: None,
            codex_session_is_parent: false,
        })
        .unwrap();
    // 首次尝试只收到拒绝事件，随后改用 HTTP 重发并得到回答。
    probe.begin_upstream_attempt(UpstreamTransport::WebSocket, AttemptTrigger::Initial);
    probe.mark_first_upstream_data(FirstByteSource::UpstreamWebSocketEvent);
    probe.begin_upstream_attempt(
        UpstreamTransport::HttpSse,
        AttemptTrigger::TransportFallback,
    );
    let upstream_started = *probe.shared.upstream_started_at.get().unwrap();
    std::thread::sleep(Duration::from_millis(20));
    let before_answer = upstream_started.elapsed().as_millis() as u64;
    probe.mark_first_upstream_data(FirstByteSource::UpstreamHttpBody);
    probe.finish_success();

    let entry = queue.try_pop().unwrap().entry;
    assert_eq!(
        entry.first_byte_source,
        Some(FirstByteSource::UpstreamHttpBody)
    );
    assert!(entry.upstream_first_byte_ms.unwrap() >= before_answer);
}

#[test]
fn unavailable_usage_has_an_explicit_reason() {
    let (producer, queue) = test_producer_with_queue(
        1,
        1_000_000,
        Arc::new(RouteRequestLogStats::default()),
        None,
    );
    let probe = producer
        .begin(RouteRequestLogStart {
            request_id: "usage-unavailable",
            started_at: Instant::now(),
            request_protocol: RequestProtocol::Http,
            request_kind: "responses",
            requested_model: "model",
            reasoning_effort: None,
            thinking_budget_tokens: None,
            codex_session_id: None,
            codex_session_is_parent: false,
        })
        .unwrap();
    probe.mark_usage_unavailable("response_tap_limit_exceeded");
    probe.mark_usage_unavailable("observer_queue_full");
    probe.finish_success();

    let entry = queue.try_pop().unwrap().entry;
    assert!(!entry.usage_reported);
    assert_eq!(
        entry.usage_unavailable_reason.as_deref(),
        Some("response_tap_limit_exceeded")
    );
}

#[test]
fn observer_panic_is_caught_and_counted() {
    let probe = RouteRequestLogProbe::detached_test_probe();
    let stats = Arc::clone(&probe.shared.producer.stats);
    probe.shield(|| panic!("synthetic observer panic"));
    assert_eq!(stats.observer_panics.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn shutdown_flush_timeout_is_bounded() {
    let (done_tx, done_rx) = oneshot::channel();
    let stats = Arc::new(RouteRequestLogStats::default());
    let mut runtime = RouteRequestLogRuntime {
        done: done_rx,
        queue: Arc::new(LogWriterQueue::new(1)),
        accepting: Arc::new(AtomicBool::new(true)),
        shutdown_timeout: Duration::from_millis(20),
        stats: Arc::clone(&stats),
    };
    let started_at = Instant::now();
    assert!(!runtime.stop().await);
    drop(done_tx);

    assert!(started_at.elapsed() < Duration::from_millis(250));
    assert_eq!(stats.shutdown_timeouts.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn timed_out_writer_blocks_restart_and_clear_until_it_exits() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(super::super::NDJSON_FILE_NAME);
    std::fs::write(&path, b"preserve until stopped\n").unwrap();
    let controller = RouteRequestLogController::with_root(directory.path().to_path_buf());
    let config = RouteRequestLogConfig {
        enabled: true,
        ..Default::default()
    };
    let (done_tx, done_rx) = oneshot::channel();
    let stats = Arc::new(RouteRequestLogStats::default());
    controller.state.lock().await.runtime = Some(RouteRequestLogRuntime {
        done: done_rx,
        queue: Arc::new(LogWriterQueue::new(1)),
        accepting: Arc::new(AtomicBool::new(true)),
        shutdown_timeout: Duration::from_millis(10),
        stats: Arc::clone(&stats),
    });

    assert!(controller.reconfigure(&config).await.is_err());
    assert!(!controller.health().await.active);
    assert!(controller.clear().await.error.is_some());
    assert_eq!(std::fs::read(&path).unwrap(), b"preserve until stopped\n");
    assert!(controller.reconfigure(&config).await.is_err());
    assert_eq!(stats.snapshot().shutdown_timeouts, 1);

    done_tx.send(()).unwrap();
    assert_eq!(
        controller.reconfigure(&config).await.unwrap(),
        RouteRequestLogReconfigure::Enabled
    );
    assert!(controller.health().await.active);
    assert_eq!(controller.stop().await.unwrap().shutdown_timeouts, 0);
}
