//! 在独立测试进程里只转发内存帧。唯一的 IPC 是测试自己创建的本机命名管道。
use super::*;
use codey_plugin_sdk::appserver::{DesktopTarget, Request};
use std::path::Path;

fn forward(home: &Path, frames: impl IntoIterator<Item = (bool, Value)>) {
    for (input, message) in frames {
        let mut line = serde_json::to_vec(&message).unwrap();
        line.push(b'\n');
        crate::codex_startup_patch::relay_test_frame(input, &line, home);
    }
}

async fn query(target: Option<&DesktopTarget>) -> DesktopEvidence {
    let body = serde_json::to_vec(&Request::desktop_evidence(target.cloned())).unwrap();
    let (status, reply) = crate::appserver_call::handle(&body).await;
    assert_eq!(status, 200);
    assert!(!reply.to_string().contains("excluded"));
    DesktopEvidence::deserialize(&reply["result"]).unwrap()
}

async fn check_frames(home: &Path) {
    let probe = query(None).await;
    assert!(probe.dispatch.is_none());
    assert!(probe.observed_calls.is_none());
    let target = |id: &str| DesktopTarget {
        endpoint: probe.endpoint.clone().unwrap(),
        attempt_id: id.into(),
    };
    let dual = target("a");
    forward(home, complete_frames(None, "ordinary", started(), thread()));
    assert_eq!(query(Some(&dual)).await, probe);
    assert!(pipe::test_relay().lock().unwrap().attempts.is_empty());

    // 原始双根顺序和快照相反。管道读到的全部字段须与直接观察同一序列一致。
    let frames = complete_frames(Some("a"), "t", started(), thread());
    let mut direct = Observer::new();
    direct.endpoint = dual.endpoint.clone();
    observe_frames(&mut direct, frames.clone());
    let expected = direct.read("a");
    forward(home, frames);
    let both = ExecutionContext::deserialize(&context()).unwrap();
    let mut one = both.clone();
    one.root_paths.truncate(1);
    for _ in 0..2 {
        let evidence = query(Some(&dual)).await;
        assert_eq!(evidence, expected);
        assert!(evidence.matches_target(&dual, "t", "one", &both));
        assert!(!evidence.matches_target(&dual, "t", "one", &one));
    }
    let mismatch = query(Some(&DesktopTarget {
        endpoint: "other".into(),
        attempt_id: dual.attempt_id.clone(),
    }))
    .await;
    assert!(mismatch.conflict && mismatch.dispatch.is_none());

    let single = target("b");
    let mut start = started();
    let mut view = thread();
    start["params"]["turn"]["rootPaths"] = json!(one.root_paths);
    view["rootPaths"] = json!(one.root_paths);
    forward(home, complete_frames(Some("b"), "single", start, view));
    let evidence = query(Some(&single)).await;
    assert!(evidence.matches_target(&single, "single", "one", &one));
    assert!(!evidence.matches_target(&single, "single", "one", &both));
    assert_eq!(query(Some(&dual)).await, expected);

    let mut incomplete = started();
    incomplete["params"]["turn"]
        .as_object_mut()
        .unwrap()
        .remove("projectId");
    forward(
        home,
        complete_frames(Some("c"), "partial", incomplete, thread()),
    );
    let partial = target("c");
    let missing = query(Some(&partial)).await;
    assert!(missing.local_start.is_none() && missing.view.is_some());
    assert!(!missing.matches_target(&partial, "partial", "one", &both));

    // 状态查询失败后，旧的完整读取不能恢复快照；重新读取不需要再派发。
    let [early, mut status, _, stale] = out_of_order_reads();
    status.1["params"]["includeTurns"] = json!(false);
    let failed = (false, json!({"id":8,"error":{"code":-1}}));
    forward(home, [early.clone(), status, failed, stale.clone()]);
    let mut ended = expected.clone();
    ended.view = None;
    assert_eq!(query(Some(&dual)).await, ended);
    forward(home, [early, stale]);
    let fresh = query(Some(&dual)).await;
    assert!(fresh.matches_target(&dual, "t", "one", &both));
    assert!(fresh.view.unwrap().sequence > expected.view.unwrap().sequence);

    // 较新的读取先报告首轮结束，但没有完整根集合；旧 active 回包不能恢复快照。
    forward(home, out_of_order_reads());
    assert_eq!(query(Some(&dual)).await, ended);
    assert_eq!(query(Some(&dual)).await, ended);
    assert_eq!(query(Some(&single)).await, evidence);

    // 桌面常用的仅状态读取也能撤销独立的单根快照。
    let status = json!({"method":"thread/read","id":9,
        "params":{"threadId":"single","includeTurns":false}});
    let reply = json!({"id":9,"result":{"thread":{"id":"single","status":{"type":"idle"}}}});
    forward(home, [(true, status), (false, reply)]);
    let mut idle = evidence;
    idle.view = None;
    assert_eq!(query(Some(&single)).await, idle);
    assert_eq!(query(None).await, probe);
    {
        let observer = pipe::test_relay().lock().unwrap();
        assert_eq!(observer.attempts.len(), 3);
        for attempt in observer.attempts.values() {
            assert_eq!(
                (attempt.calls.thread_start, attempt.calls.turn_start),
                (1, 1)
            );
        }
    }
    forward(
        home,
        [(
            true,
            json!({"id": "turn/start:codey:wrong-method", "method": "turn/steer", "params": {"threadId": "t"}}),
        )],
    );
    assert!(
        pipe::test_relay()
            .lock()
            .unwrap()
            .read("wrong-method")
            .conflict,
        "relay must forward marked non-turn/start requests to the observer"
    );
}

pub(super) async fn check() {
    let home = tempfile::tempdir().unwrap();
    let mut env = Vec::new();
    pipe::prepare(&mut env, true).await;
    let (_, address) = env.pop().unwrap();
    let state = pipe::test_relay();
    let (done, stopped) = tokio::sync::oneshot::channel();
    let worker = std::thread::spawn(move || {
        let result = pipe::serve(&address, state);
        done.send(result).unwrap();
    });
    check_frames(home.path()).await;
    pipe::prepare(&mut env, false).await;
    assert_eq!(query(None).await, DesktopEvidence::default());
    let result = tokio::time::timeout(std::time::Duration::from_secs(3), stopped)
        .await
        .expect("discarding the channel must release the relay")
        .unwrap();
    let error = result.unwrap_err();
    assert!(
        matches!(
            error.kind(),
            std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::UnexpectedEof
        ),
        "unexpected relay shutdown: {error:?}"
    );
    worker.join().unwrap();
}
