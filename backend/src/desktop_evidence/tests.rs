use super::*;
use serde_json::json;

fn context() -> Value {
    let roots = if cfg!(windows) {
        ["C:/fixture/a", "C:/fixture/b"]
    } else {
        ["/fixture/a", "/fixture/b"]
    };
    json!({"hostId":"local", "projectId":"project", "rootPaths":roots, "cwd":roots[0],
        "modelProvider":"router", "model":"example", "reasoningEffort":"high"})
}

fn create() -> Value {
    json!({"id":"thread/start:codey:a", "method":"thread/start", "params":{}})
}

fn send() -> Value {
    json!({"id":"turn/start:codey:a", "method":"turn/start", "params":{"threadId":"t", "input":"excluded"}})
}

fn receipt() -> Value {
    json!({"id":"turn/start:codey:a", "result":{"turn":{"id":"one"}}})
}

fn started() -> Value {
    let mut turn = context();
    turn["id"] = json!("one");
    turn["status"] = json!("inProgress");
    json!({"method":"turn/started", "params":{"threadId":"t", "turn":turn}})
}

fn item() -> Value {
    json!({"method":"item/started", "params":{"threadId":"t", "turnId":"one", "item":{"type":"agentMessage","text":"excluded"}}})
}

fn read() -> Value {
    json!({"method":"thread/read", "id":7, "params":{"threadId":"t","includeTurns":true}})
}

fn thread() -> Value {
    let mut thread = context();
    thread["id"] = json!("t");
    thread["status"] = json!({"type":"active"});
    thread["turns"] = json!([{"id":"one", "status":"inProgress", "items":["excluded"]}]);
    thread["rootPaths"].as_array_mut().unwrap().reverse();
    thread
}

fn sent() -> Observer {
    let mut o = Observer::new();
    o.request(&create());
    o.output(&json!({"id":"thread/start:codey:a","result":{"thread":{"id":"t"}}}));
    o.request(&send());
    o
}

fn complete_frames(
    attempt: Option<&str>,
    thread_id: &str,
    mut start: Value,
    mut snapshot: Value,
) -> [(bool, Value); 8] {
    let mut create = create();
    let mut send = send();
    let mut receipt = receipt();
    let mut item = item();
    let mut read = read();
    create["id"] = attempt.map_or_else(|| json!(1), |id| json!(format!("thread/start:codey:{id}")));
    send["id"] = attempt.map_or_else(|| json!(2), |id| json!(format!("turn/start:codey:{id}")));
    receipt["id"] = send["id"].clone();
    let created = json!({"id":create["id"],"result":{"thread":{"id":thread_id}}});
    for msg in [&mut send, &mut start, &mut item, &mut read] {
        msg["params"]["threadId"] = json!(thread_id);
    }
    snapshot["id"] = json!(thread_id);
    [
        (true, create),
        (false, created),
        (true, send),
        (false, start),
        (false, receipt),
        (false, item),
        (true, read),
        (false, json!({"id":7, "result":{"thread":snapshot}})),
    ]
}

fn observe_frames(o: &mut Observer, frames: impl IntoIterator<Item = (bool, Value)>) {
    for (input, message) in frames {
        o.observe_line(&serde_json::to_vec(&message).unwrap(), input);
    }
}

fn complete() -> Observer {
    let mut o = Observer::new();
    observe_frames(&mut o, complete_frames(Some("a"), "t", started(), thread()));
    o
}

#[test]
fn observes_only_correlated_local_execution_and_fresh_view() {
    let o = complete();
    let seq = o.sequence;
    let e = o.read("a");
    assert!(!e.conflict);
    assert_eq!(o.read("a"), e);
    assert_eq!(o.sequence, seq);
    assert!(o.read("unknown").dispatch.is_none());
    assert!(o.read("unknown").observed_calls.is_none());
    assert_ne!(o.endpoint, Observer::new().endpoint);
    let data = serde_json::to_value(&e).unwrap();
    assert!(!data.to_string().contains("excluded"));
    assert_eq!(
        data["observedCalls"],
        json!({"threadStart":1,"turnStart":1})
    );
    let d = &data["dispatch"];
    assert_eq!(d["threadId"], "t");
    assert_eq!(d["turnId"], "one");
    assert_eq!(d["attemptId"], "a");
    assert_eq!(d["endpoint"], o.endpoint);
    let start = &data["localStart"];
    let view = &data["view"];
    for k in ["endpoint", "attemptId", "threadId", "turnId"] {
        assert_eq!(start[k], d[k]);
    }
    assert_eq!(view["endpoint"], o.endpoint);
    assert_eq!(view["thread"]["id"], "t");
    assert_eq!(
        view["firstTurn"],
        json!({"id":"one","attemptId":"a","status":"inProgress"})
    );
    assert_eq!(view["thread"]["status"]["type"], "active");
    for (k, v) in context().as_object().unwrap() {
        assert_eq!(&start[k], v);
        assert_eq!(&view["thread"][k], v);
    }
    assert!(e.view.unwrap().sequence > e.dispatch.unwrap().sequence);
}

#[test]
fn checks_both_observations_against_the_original_target() {
    use codey_plugin_sdk::appserver::DesktopTarget;
    let o = complete();
    let e = o.read("a");
    let target = DesktopTarget {
        endpoint: o.endpoint,
        attempt_id: "a".into(),
    };
    let mut expected = ExecutionContext::deserialize(&context()).unwrap();
    expected.root_paths.reverse();
    assert!(e.matches_target(&target, "t", "one", &expected));
    assert!(!e.matches_target(&target, "other", "one", &expected));
    assert!(!e.matches_target(&target, "t", "other", &expected));
    for (pointer, value) in [
        ("/endpoint", json!("")),
        ("/conflict", json!(true)),
        ("/observedCalls", Value::Null),
        ("/observedCalls/threadStart", json!(2)),
        ("/observedCalls/turnStart", json!(0)),
        ("/dispatch/attemptId", json!("b")),
        ("/localStart/endpoint", json!("foreign")),
        ("/localStart/turnId", json!("other")),
        ("/localStart/hostId", json!("remote")),
        ("/localStart/projectId", json!("other")),
        ("/localStart/rootPaths", json!([context()["cwd"]])),
        (
            "/localStart/rootPaths",
            json!([context()["cwd"], format!("{}/other", expected.cwd)]),
        ),
        (
            "/localStart/rootPaths",
            json!([
                expected.root_paths[0],
                expected.root_paths[1],
                format!("{}/extra", expected.cwd)
            ]),
        ),
        ("/view/endpoint", json!("foreign")),
        ("/view/firstTurn/attemptId", json!("b")),
        (
            "/view/sequence",
            json!(e.dispatch.as_ref().unwrap().sequence),
        ),
        ("/view/thread/projectId", json!("other")),
        ("/view/thread/rootPaths", json!([])),
    ] {
        let mut bad = json!(e);
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(
            !DesktopEvidence::deserialize(&bad)
                .unwrap()
                .matches_target(&target, "t", "one", &expected),
            "{pointer}"
        );
    }
    expected.root_paths.pop();
    assert!(!e.matches_target(&target, "t", "one", &expected));
    for (field, value) in [
        ("projectId", json!("  ")),
        ("modelProvider", json!("")),
        ("hostId", json!("remote")),
        ("cwd", json!("relative")),
        ("rootPaths", json!([context()["cwd"], context()["cwd"]])),
    ] {
        let mut bad = json!(e);
        bad["localStart"][field] = value.clone();
        bad["view"]["thread"][field] = value;
        let bad = DesktopEvidence::deserialize(&bad).unwrap();
        let expected = &bad.local_start.as_ref().unwrap().context;
        assert!(
            !bad.matches_target(&target, "t", "one", expected),
            "{field}"
        );
    }
}

#[test]
fn counts_marked_requests_even_without_receipts_or_after_conflict() {
    let mut o = Observer::new();
    o.request(&create());
    let created = o.read("a");
    assert_eq!(
        created.observed_calls,
        Some(ObservedCalls {
            thread_start: 1,
            turn_start: 0,
        })
    );
    assert!(created.dispatch.is_none());
    assert_eq!(o.read("a"), created);

    let mut o = sent();
    let pending = o.read("a");
    assert_eq!(pending.observed_calls.unwrap().turn_start, 1);
    assert!(pending.dispatch.is_none());
    o.output(&receipt());
    o.output(&receipt());
    assert_eq!(o.read("a").observed_calls, pending.observed_calls);
    o.request(&send());
    o.request(&create());
    o.output(&receipt());
    let duplicate = o.read("a");
    assert_eq!(
        duplicate.observed_calls,
        Some(ObservedCalls {
            thread_start: 2,
            turn_start: 2,
        })
    );
    assert!(duplicate.conflict && duplicate.dispatch.is_none());
}

#[test]
fn no_binding_from_missing_receipt_history_or_started_notification_alone() {
    let mut o = sent();
    o.output(&started());
    o.request(&read());
    o.output(&receipt());
    o.output(&json!({"id":7,"result":{"thread":thread()}}));
    assert!(o.read("a").view.is_none());
    assert!(o.read("a").local_start.is_none());
    let mut other = item();
    other["params"]["threadId"] = json!("another");
    o.output(&other);
    assert!(o.read("a").local_start.is_none());
    let a = o.attempts.get_mut("a").unwrap();
    let seq = a.dispatch.unwrap();
    for old in [seq - 1, seq] {
        a.snapshot("a", &o.endpoint, a.view_floor, old, &thread());
        assert!(a.view.is_none());
    }
    let mut lost = sent();
    lost.output(&started());
    lost.output(&item());
    assert!(lost.read("a").dispatch.is_none());
    assert!(lost.read("a").local_start.is_none());
    lost.output(&receipt());
    assert!(lost.read("a").local_start.is_some());
}

#[test]
fn never_fills_in_missing_execution_or_view_fields() {
    for field in context().as_object().unwrap().keys() {
        let mut o = sent();
        let mut event = started();
        event["params"]["turn"]
            .as_object_mut()
            .unwrap()
            .remove(field);
        o.output(&receipt());
        o.output(&event);
        o.output(&item());
        o.request(&read());
        o.output(&json!({"id":7,"result":{"thread":thread()}}));
        assert!(o.read("a").view.is_some(), "{field}");
        assert!(o.read("a").local_start.is_none(), "{field}");
        let mut missing = thread();
        missing.as_object_mut().unwrap().remove(field);
        o.request(&read());
        o.output(&json!({"id":7,"result":{"thread":missing}}));
        assert!(o.read("a").view.is_none(), "{field}");
    }
}

#[test]
fn conflicts_cannot_be_repaired_by_repeating_a_good_event() {
    for bad in [
        json!({"id":"thread/start:codey:a","result":{"thread":{"id":"other"}}}),
        json!({"id":"turn/start:codey:a","result":{"turn":{"id":"other"}}}),
        json!({"method":"item/started","params":{"threadId":"t","turnId":"other","item":{"type":"reasoning"}}}),
    ] {
        let mut o = complete();
        o.output(&bad);
        o.output(&receipt());
        o.output(&started());
        let e = o.read("a");
        assert!(e.conflict && e.dispatch.is_none() && e.view.is_none());
    }
    for duplicate in [
        create(),
        send(),
        json!({"method":"turn/start","id":9,"params":{"threadId":"t"}}),
    ] {
        let mut o = complete();
        o.request(&duplicate);
        assert!(o.read("a").conflict);
    }
    let mut o = complete();
    let before = o.read("a");
    o.output(&receipt());
    o.output(&item());
    assert_eq!(o.read("a"), before);
    o.output(&json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"one"}}}));
    assert!(o.read("a").view.is_none());
}

#[test]
fn conflicting_envelopes_and_ambiguous_first_turn_stay_rejected() {
    for bad in [
        json!({"id":"thread/start:codey:a","result":{"thread":{"id":"t","attemptId":"b"}}}),
        json!({"id":"turn/start:codey:a","result":{"threadId":"other","turn":{"id":"one"}}}),
        json!({"id":"turn/start:codey:a","result":{"turn":{"id":"one","status":"failed"}}}),
        json!({"method":"turn/started","params":{"threadId":"t","endpoint":"other","turn":{"id":"one"}}}),
        json!({"method":"turn/started","params":{"threadId":"other","attemptId":"a","turn":{"id":"one"}}}),
    ] {
        let mut o = complete();
        o.output(&bad);
        o.output(&receipt());
        assert!(o.read("a").conflict, "{bad}");
    }
    for (field, value) in [
        ("attemptId", json!("b")),
        ("endpoint", json!("other")),
        ("turns", json!([{"id":"previous"},{"id":"one"}])),
    ] {
        let mut o = complete();
        let mut bad = thread();
        bad[field] = value;
        for snapshot in [bad, thread()] {
            o.request(&read());
            o.output(&json!({"id":7,"result":{"thread":snapshot}}));
        }
        assert!(o.read("a").conflict, "{field}");
    }
}

#[test]
fn observation_gaps_and_overlapping_read_ids_cannot_reuse_a_view() {
    let mut o = sent();
    o.request(&read());
    o.output(&receipt());
    let mut parallel = read();
    parallel["id"] = json!(8);
    o.request(&parallel);
    o.request(&read());
    o.output(&json!({"id":7,"result":{"thread":thread()}}));
    assert!(o.read("a").conflict);

    for gap in [None, Some(b"{\"id\":".as_slice())] {
        let mut o = complete();
        if let Some(bytes) = gap {
            o.observe_line(bytes, false);
        } else {
            o.observation_gap();
        }
        o.request(&read());
        o.output(&json!({"id":7,"result":{"thread":thread()}}));
        assert!(o.read("a").view.is_none());
        o.request(&json!({"id":"thread/start:codey:b","method":"thread/start"}));
        assert!(!o.attempts["b"].ended);
    }
    let mut o = complete();
    let mut incomplete = started();
    incomplete["params"]["turn"]
        .as_object_mut()
        .unwrap()
        .remove("model");
    o.output(&incomplete);
    o.output(&started());
    o.output(&item());
    assert!(o.read("a").local_start.is_none());
}

#[test]
fn unanswered_reads_freeze_only_the_overflowing_attempt() {
    let mut o = complete();
    observe_frames(
        &mut o,
        complete_frames(Some("b"), "other", started(), thread()),
    );
    let other = o.read("b");
    let before = o.read("a");
    let mut status = read();
    status["params"]["includeTurns"] = json!(false);
    for i in 0..MAX_PENDING_READS {
        status["id"] = json!(format!("pending-{i}"));
        o.request(&status);
    }
    assert_eq!(o.read("a"), before);
    o.request(&read());
    assert!(o.attempts["a"].pending_reads.is_empty());
    assert_eq!(o.attempts["a"].pending_id_bytes, 0);
    o.output(&json!({"id":"pending-0","result":{"thread":thread()}}));
    o.request(&read());
    o.output(&json!({"id":7,"result":{"thread":thread()}}));
    let after = o.read("a");
    assert!(after.view.is_none());
    assert_eq!(after.observed_calls, before.observed_calls);
    assert_eq!(o.read("b"), other);
}

#[test]
fn read_limits_apply_to_outstanding_requests_only() {
    let mut o = complete();
    let mut request = read();
    for i in 0..=MAX_PENDING_READS {
        request["id"] = json!(format!("read-{i}"));
        o.request(&request);
        o.output(&json!({"id":request["id"],"result":{"thread":thread()}}));
    }
    assert!(o.read("a").view.is_some());
    assert_eq!(o.attempts["a"].pending_id_bytes, 0);
    request["id"] = json!("a".repeat(MAX_PENDING_ID_BYTES));
    o.request(&request);
    assert!(!o.attempts["a"].ended);
    request["id"] = json!("b");
    o.request(&request);
    assert!(o.attempts["a"].ended);
    assert!(o.attempts["a"].pending_reads.is_empty());
}

#[test]
fn missing_create_receipt_unmarked_traffic_and_exhausted_slots_never_bind() {
    let mut o = Observer::new();
    o.observe_line(br#"{"id":1,"method":"thread/start"}"#, true);
    o.output(&json!({"id":1,"result":{"thread":{"id":"t"}}}));
    o.observe_line(
        br#"{"id":2,"method":"turn/start","params":{"threadId":"t"}}"#,
        true,
    );
    o.output(&json!({"id":2,"result":{"turn":{"id":"one","clientTurnId":"a"}}}));
    o.output(&started());
    o.output(&item());
    o.request(&read());
    o.output(&json!({"id":7,"result":{"thread":thread()}}));
    assert!(o.attempts.is_empty());
    assert!(o.read("a").observed_calls.is_none());
    o.request(&create());
    o.request(&send());
    o.output(&receipt());
    o.output(&json!({"id":"thread/start:codey:a","result":{"thread":{"id":"t"}}}));
    assert!(o.read("a").conflict && o.read("a").dispatch.is_none());
    for n in 1..=MAX_ATTEMPTS {
        o.request(&json!({"id":format!("{CREATE}{n}"), "method":"thread/start"}));
    }
    assert_eq!(o.attempts.len(), MAX_ATTEMPTS);
    assert!(!o.attempts.contains_key(&MAX_ATTEMPTS.to_string()));
    assert!(o.read("a").conflict);
}

#[test]
fn status_only_reads_can_revoke_but_never_supply_a_view() {
    let status =
        json!({"id":8,"method":"thread/read","params":{"threadId":"t","includeTurns":false}});
    let mut o = sent();
    o.output(&receipt());
    o.output(&started());
    o.output(&item());
    o.request(&status);
    o.output(&json!({"id":8,"result":{"thread":thread()}}));
    assert!(o.read("a").view.is_none());

    let mut o = complete();
    let before = o.read("a");
    o.request(&status);
    o.output(&json!({"id":8,"result":{"thread":{"id":"t","status":"active"}}}));
    assert_eq!(o.read("a"), before);

    for reply in [
        json!({"id":8,"error":{"code":-1}}),
        json!({"id":8,"result":{"thread":{"id":"t"}}}),
    ] {
        let mut o = complete();
        o.request(&status);
        o.output(&reply);
        assert!(o.read("a").view.is_none());
    }

    for state in [json!({"type":"idle"}), json!("systemError")] {
        let mut o = complete();
        o.request(&status);
        o.output(&json!({"id":8,"result":{"thread":{"id":"t","status":state}}}));
        assert!(o.read("a").view.is_none(), "{state}");
        o.request(&read());
        o.output(&json!({"id":7,"result":{"thread":thread()}}));
        assert!(o.read("a").view.is_none());
    }
}

fn out_of_order_reads() -> [(bool, Value); 4] {
    let mut later = read();
    later["id"] = json!(8);
    let mut finished = thread();
    finished["turns"][0]["status"] = json!("completed");
    finished.as_object_mut().unwrap().remove("rootPaths");
    [
        (true, read()),
        (true, later),
        (false, json!({"id":8,"result":{"thread":finished}})),
        (false, json!({"id":7,"result":{"thread":thread()}})),
    ]
}

#[test]
fn an_older_read_cannot_restore_a_view_after_a_newer_read_fails() {
    for with_turns in [true, false] {
        for reply in [
            json!({"id":8,"error":{"code":-1}}),
            json!({"id":8,"result":{"thread":{"id":"t"}}}),
        ] {
            let mut o = complete();
            let [early, mut later, _, stale] = out_of_order_reads();
            later.1["params"]["includeTurns"] = json!(with_turns);
            observe_frames(&mut o, [early, later, (false, reply), stale]);
            assert!(o.read("a").view.is_none(), "includeTurns={with_turns}");
            o.request(&read());
            o.output(&json!({"id":7,"result":{"thread":thread()}}));
            assert!(o.read("a").view.is_some());
        }
    }
}

#[test]
fn only_the_latest_full_read_can_publish_but_older_terminal_evidence_still_counts() {
    let [early, later, _, stale] = out_of_order_reads();
    let fresh = json!({"id":8,"result":{"thread":thread()}});
    let mut o = complete();
    observe_frames(&mut o, [early.clone(), later.clone(), stale.clone()]);
    assert!(o.read("a").view.is_none());
    o.output(&fresh);
    assert!(o.read("a").view.is_some());

    for response in [stale.1, json!({"id":7,"error":{"code":-1}})] {
        observe_frames(
            &mut o,
            [early.clone(), later.clone(), (false, fresh.clone())],
        );
        let before = o.read("a");
        assert!(before.view.is_some());
        o.output(&response);
        assert_eq!(o.read("a"), before);
    }

    observe_frames(&mut o, [early, later, (false, fresh)]);
    assert!(o.read("a").view.is_some());
    let mut finished = thread();
    finished["turns"][0]["status"] = json!("completed");
    o.output(&json!({"id":7,"result":{"thread":finished}}));
    assert!(o.read("a").view.is_none());
}

#[test]
fn terminal_first_turn_without_full_context_invalidates_an_older_pending_view() {
    let mut o = complete();
    observe_frames(&mut o, out_of_order_reads());
    assert!(o.read("a").view.is_none());
}

#[test]
fn rejects_inactive_status_and_mismatched_config_or_workspace() {
    for (pointer, value) in [
        ("/status/type", json!("idle")),
        ("/turns/0/status", json!("completed")),
        ("/turns/0/id", json!("other")),
        ("/id", json!("other")),
        ("/hostId", json!("remote")),
        ("/projectId", json!("other")),
        ("/rootPaths", json!([context()["cwd"]])),
        ("/cwd", json!(context()["rootPaths"][1])),
        ("/modelProvider", json!("other")),
        ("/model", json!("other")),
        ("/reasoningEffort", json!("low")),
    ] {
        let mut o = complete();
        let mut bad = thread();
        *bad.pointer_mut(pointer).unwrap() = value;
        o.request(&read());
        o.output(&json!({"id":7,"result":{"thread":bad}}));
        assert!(o.read("a").view.is_none(), "{pointer}");
    }
}

#[cfg(windows)]
mod relay;

#[cfg(windows)]
#[tokio::test]
async fn bridge_reads_only_the_authenticated_relay_and_never_sends_app_server_requests() {
    // RELAY 是进程级 OnceLock，不能让并行的 stdio 测试向本用例插入事件。
    const CHILD: &str = "CODEY_TEST_EVIDENCE_RELAY";
    const DONE: &str = "desktop evidence relay checked";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "desktop_evidence::tests::bridge_reads_only_the_authenticated_relay_and_never_sends_app_server_requests",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env_remove("CODEY_APP_STATE_DIR")
            .env_remove(crate::codex_startup_patch::CLI_WRAPPER_MISC_MODEL_FILE_ENV)
            .env_remove(crate::codex_startup_patch::CLI_WRAPPER_NATIVE_RESUME_URL_ENV)
            .env_remove(pipe::ENV)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains(DONE),
            "relay test did not complete: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    relay::check().await;
    println!("{DONE}");
}

#[test]
fn duplicate_read_id_at_quota_and_reserved_prefix_mark_conflict() {
    let mut o = complete();
    for i in 0..MAX_PENDING_READS {
        o.request(&json!({
            "id": i,
            "method": "thread/read",
            "params": {"threadId": "t", "includeTurns": false}
        }));
    }
    o.request(&json!({
        "id": 0,
        "method": "thread/read",
        "params": {"threadId": "t", "includeTurns": true}
    }));
    assert!(o.read("a").conflict);

    let mut reserved = complete();
    reserved.request(&json!({
        "id": "turn/start:codey:other",
        "method": "thread/read",
        "params": {"threadId": "t", "includeTurns": true}
    }));
    assert!(reserved.read("a").conflict);
}

#[test]
fn ended_attempt_still_rejects_reuse_on_another_thread() {
    for params in [
        json!({"threadId":"other","attemptId":"a"}),
        json!({"threadId":"other","turn":{"attemptId":"a"}}),
    ] {
        let mut o = complete();
        o.output(&json!({"method":"turn/completed","params":{"threadId":"t"}}));
        assert!(o.read("a").dispatch.is_some());
        o.output(&json!({"method":"turn/started","params":params}));
        let evidence = o.read("a");
        assert!(evidence.conflict);
        assert!(evidence.dispatch.is_none() && evidence.local_start.is_none());
    }
}

#[test]
fn ended_attempt_ignores_later_notifications_and_accepts_string_active_status() {
    let mut o = complete();
    o.output(&json!({"method": "turn/completed", "params": {"threadId": "t"}}));
    o.output(&json!({
        "method": "turn/started",
        "params": {"threadId": "t", "turn": {"id": "turn-2", "attemptId": "later"}}
    }));
    assert!(!o.read("a").conflict);

    let mut string_status = complete();
    string_status.output(&json!({
        "method": "thread/status/changed",
        "params": {"threadId": "t", "status": "active"}
    }));
    string_status.request(&read());
    let mut active_thread = thread();
    active_thread["status"] = json!("active");
    string_status.output(&json!({"id": 7, "result": {"thread": active_thread}}));
    assert!(string_status.read("a").view.is_some());
}
