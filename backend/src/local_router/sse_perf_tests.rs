use super::*;

/// 固定输入的本地微基准，不访问上游；仅比较 SSE 重写路径的 CPU 开销。
#[test]
#[ignore = "opt-in SSE rewrite microbenchmark"]
fn sse_rewrite_microbenchmark() {
    for (payload_bytes, frames_per_chunk, iterations) in
        [(64, 1, 40_000), (64, 16, 2_500), (65_536, 1, 160)]
    {
        let frame = format!(
            "data: {{\"type\":\"response.output_text.delta\",\"delta\":\"{}\"}}\n\n",
            "x".repeat(payload_bytes)
        );
        let input = frame.repeat(frames_per_chunk).into_bytes();
        let mut elapsed_us = Vec::new();
        for _ in 0..7 {
            let mut rewriter = ResponsesSseRewriter::new(None, true, None);
            assert_eq!(rewriter.push(&input).unwrap(), input);
            let start = Instant::now();
            let mut bytes = 0;
            for _ in 0..iterations {
                let output = rewriter.push(std::hint::black_box(&input)).unwrap();
                bytes += std::hint::black_box(output).len();
            }
            elapsed_us.push(start.elapsed().as_secs_f64() * 1_000_000.0);
            assert_eq!(bytes, input.len() * iterations);
            assert!(rewriter.finish_tail().unwrap().is_empty());
        }
        elapsed_us.sort_by(f64::total_cmp);
        println!(
            "SSE_REWRITE_BENCH {}",
            json!({"payload_bytes":payload_bytes,"frames_per_chunk":frames_per_chunk,
                "iterations":iterations,"samples":elapsed_us.len(),
                "median_us":elapsed_us[elapsed_us.len()/2],
                "min_us":elapsed_us[0],"max_us":elapsed_us[elapsed_us.len()-1]})
        );
    }
}

/// 构造路由快照和重复解析模型别名的本地基准，不访问上游网络。
#[test]
#[ignore = "opt-in local router snapshot microbenchmark"]
fn local_router_snapshot_microbenchmark() {
    let (config, _, _) = crate::local_router::tests::router_config(
        "http://127.0.0.1:9/v1".to_string(),
    );
    let mut build_samples_us = Vec::new();
    let mut lookup_samples_us = Vec::new();
    for _ in 0..7 {
        let started = Instant::now();
        let snapshot = RouterSnapshot::from_config(&config);
        build_samples_us.push(started.elapsed().as_secs_f64() * 1_000_000.0);

        let started = Instant::now();
        let mut routes = 0usize;
        for _ in 0..100_000 {
            let selection = snapshot
                .target_for_request("provider-model", None, None)
                .unwrap();
            routes += std::hint::black_box(selection.route.provider_id.len());
        }
        lookup_samples_us.push(started.elapsed().as_secs_f64() * 1_000_000.0);
        assert_eq!(routes, 100_000 * "route-a".len());
    }
    build_samples_us.sort_by(f64::total_cmp);
    lookup_samples_us.sort_by(f64::total_cmp);
    eprintln!(
        "LOCAL_ROUTER_SNAPSHOT_BENCH {}",
        json!({
            "build_iterations": 7,
            "lookup_iterations": 100_000,
            "build_median_us": build_samples_us[3],
            "build_min_us": build_samples_us[0],
            "build_max_us": build_samples_us[6],
            "lookup_median_us": lookup_samples_us[3],
            "lookup_min_us": lookup_samples_us[0],
            "lookup_max_us": lookup_samples_us[6],
        })
    );
}

#[test]
#[ignore = "opt-in native SSE terminal microbenchmark"]
fn native_sse_terminal_microbenchmark() {
    for (payload_bytes, frames_per_chunk, iterations) in
        [(64, 1, 40_000), (64, 16, 2_500), (65_536, 1, 160)]
    {
        let frame = format!(
            "data: {{\"type\":\"response.output_text.delta\",\"delta\":\"{}\"}}\n\n",
            "x".repeat(payload_bytes)
        );
        let input = Bytes::from(frame.repeat(frames_per_chunk).into_bytes());
        let mut elapsed_us = Vec::new();
        for _ in 0..7 {
            let mut rewriter =
                ResponsesSseRewriter::new(None, false, None).with_terminal_validation();
            assert_eq!(rewriter.push_bytes(input.clone()).unwrap().unwrap(), input);
            assert!(!rewriter.terminal());
            let start = Instant::now();
            let mut bytes = 0;
            for _ in 0..iterations {
                let forwarded = rewriter
                    .push_bytes(std::hint::black_box(input.clone()))
                    .unwrap()
                    .unwrap();
                bytes += std::hint::black_box(forwarded).len();
                assert!(!rewriter.terminal());
            }
            elapsed_us.push(start.elapsed().as_secs_f64() * 1_000_000.0);
            assert_eq!(bytes, input.len() * iterations);
            let completed = Bytes::from_static(b"data: {\"type\":\"response.completed\"}\n\n");
            assert_eq!(
                rewriter.push_bytes(completed.clone()).unwrap().unwrap(),
                completed
            );
            assert!(rewriter.finish_tail().unwrap().is_empty());
            rewriter.ensure_terminal().unwrap();
            assert!(rewriter.terminal());
        }
        elapsed_us.sort_by(f64::total_cmp);
        println!(
            "NATIVE_SSE_TERMINAL_BENCH {}",
            json!({"payload_bytes":payload_bytes,"frames_per_chunk":frames_per_chunk,
                "iterations":iterations,"samples":elapsed_us.len(),
                "median_us":elapsed_us[elapsed_us.len()/2],
                "min_us":elapsed_us[0],"max_us":elapsed_us[elapsed_us.len()-1]})
        );
    }
}

#[tokio::test]
async fn native_sse_forwards_first_delta_before_completion_and_keeps_log_usage() {
    const FIRST: &[u8] = b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n";
    const LAST: &[u8] = b"data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":7,\"output_tokens\":2}}}\n\n";
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = upstream.local_addr().unwrap();
    let (allow_completion, wait_for_client) = oneshot::channel();
    let mock = tokio::spawn(async move {
        let (mut socket, _) = upstream.accept().await.unwrap();
        read_http_request(&mut socket).await.unwrap();
        socket.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n").await.unwrap();
        write_chunked_frame(&mut socket, FIRST, "test first delta")
            .await
            .unwrap();
        wait_for_client.await.unwrap();
        write_chunked_frame(&mut socket, LAST, "test completion")
            .await
            .unwrap();
        socket.write_all(b"0\r\n\r\n").await.unwrap();
    });
    let response = test_http_client_builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{address}/responses"))
        .send()
        .await
        .unwrap();
    let downstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = downstream.local_addr().unwrap();
    let probe = RouteRequestLogProbe::detached_test_probe();
    let proxy_probe = probe.clone();
    let proxy = tokio::spawn(async move {
        let (mut socket, _) = downstream.accept().await.unwrap();
        write_proxy_response(&mut socket, response, Some(&proxy_probe), true).await
    });
    let mut client = TcpStream::connect(address).await.unwrap();
    let mut wire = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), async {
        while !wire.windows(FIRST.len()).any(|bytes| bytes == FIRST) {
            assert_ne!(client.read_buf(&mut wire).await.unwrap(), 0);
        }
    })
    .await
    .expect("首个 delta 必须在上游生成完成之前转发");
    allow_completion.send(()).unwrap();
    client.read_to_end(&mut wire).await.unwrap();
    proxy.await.unwrap().unwrap();
    mock.await.unwrap();
    assert!(wire.windows(LAST.len()).any(|bytes| bytes == LAST));
    tokio::time::timeout(Duration::from_secs(2), async {
        while probe.token_usage_for_test().output_tokens != Some(2) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("共享输出缓冲区应完整交给异步日志消费");
    assert_eq!(probe.token_usage_for_test().input_tokens, Some(7));
}

/// 计时从工具已发送、正文已开始后算起，排除 UUID 生成和网络写入。
#[test]
#[ignore = "opt-in tool stream microbenchmark"]
fn sse_tool_stream_microbenchmark() {
    let bridge = ResponsesToolBridge::default();
    for count in [0, 8, 128, 1024] {
        let mut state = ResponsesSseState::new("test", &bridge);
        for index in 0..count {
            let events = state
                .tool_delta(
                    index,
                    Some(&format!("call-{index}")),
                    Some("lookup"),
                    Some("{}"),
                    None,
                )
                .unwrap();
            assert_eq!(events.len(), 2);
        }
        assert_eq!(state.ensure_message().unwrap().len(), 1);
        let mut samples = Vec::new();
        for _ in 0..7 {
            let start = Instant::now();
            for _ in 0..2000 {
                assert!(
                    std::hint::black_box(&mut state)
                        .ensure_message()
                        .unwrap()
                        .is_empty()
                );
            }
            samples.push(start.elapsed().as_nanos());
        }
        samples.sort_unstable();
        println!(
            "tools={count} iterations=2000 median_ns={} samples={samples:?}",
            samples[3]
        );
    }
}

/// 文本和推理不断切换时，每次新增输出都应只结束前一项。
#[test]
#[ignore = "opt-in interleaved SSE microbenchmark"]
fn sse_interleaved_output_microbenchmark() {
    let bridge = ResponsesToolBridge::default();
    for pairs in [512, 2048, 8192] {
        let mut samples = Vec::new();
        for _ in 0..7 {
            let mut state = ResponsesSseState::new("test", &bridge);
            let start = Instant::now();
            for i in 0..pairs {
                let message = state.ensure_message().unwrap();
                assert_eq!(message.len(), if i == 0 { 1 } else { 2 });
                let reasoning = state.reasoning_delta("x").unwrap();
                assert_eq!(reasoning.len(), 3);
                std::hint::black_box((message, reasoning));
            }
            samples.push(start.elapsed().as_nanos());
            assert_eq!(state.output_order.len(), pairs * 2);
        }
        samples.sort_unstable();
        println!(
            "interleaved pairs={pairs} median_ns={} samples={samples:?}",
            samples[3]
        );
    }
}
