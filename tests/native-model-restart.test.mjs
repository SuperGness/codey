import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import test from "node:test";

// Opt in with CODEY_TEST_NATIVE_CLI and a freshly built CODEY_TEST_BINARY.
// All app-server state and model requests stay in a temporary home and localhost.
test("native restart restores confirmed choices and turn models without overriding newer native settings", {
  skip: !process.env.CODEY_TEST_NATIVE_CLI || !process.env.CODEY_TEST_BINARY,
  timeout: 120_000,
}, async () => {
  const home = await mkdtemp(join(tmpdir(), "codey-model-restart-"));
  const native = resolve(process.env.CODEY_TEST_NATIVE_CLI);
  const binary = resolve(process.env.CODEY_TEST_BINARY);
  const env = { PATH: process.env.PATH, HOME: process.env.HOME, CODEX_HOME: home };
  const requests = [];
  let interruptTarget = null;
  const server = createServer((request, response) => {
    requests.push(request.url);
    // 保持待中断的请求处于运行状态，避免模拟错误先结束这一轮对话。
    if (request.url === interruptTarget) {
      request.resume();
      response.writeHead(200, { "Content-Type": "text/event-stream" });
      response.write(": waiting for interrupt\n\n");
      return;
    }
    response.writeHead(400, { "Content-Type": "application/json" });
    response.end(JSON.stringify({ error: { message: "Synthetic model persistence test" } }));
  });
  server.on("upgrade", (request, socket) => {
    requests.push(request.url);
    socket.end("HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const loopback = `http://127.0.0.1:${server.address().port}`;
  const clients = [];
  try {
    const dump = spawnSync(native, ["debug", "models", "--bundled"], {
      env, encoding: "utf8", timeout: 20_000, maxBuffer: 32 * 1024 * 1024,
    });
    assert.equal(dump.status, 0, dump.stderr);
    const bundled = JSON.parse(dump.stdout);
    const source = (Array.isArray(bundled) ? bundled : bundled.models)
      .find((model) => model.slug === "gpt-6-astra");
    assert.ok(source, "native bundled catalog must provide a runtime model template");
    const defaultModel = "probe/model-a";
    const selectedModel = "probe/model-b";
    const officialModel = `codey-official-account-default/${source.slug}`;
    const catalogPath = join(home, "catalog.json");
    const models = [defaultModel, selectedModel, `third/${source.slug}`, officialModel, `codey-official-account-other/${source.slug}`];
    await writeFile(catalogPath, JSON.stringify({ models: models.map((slug) => ({
      ...source, slug, display_name: slug, prefer_websockets: false,
    })) }));
    const overrides = [
      `model=${JSON.stringify(defaultModel)}`,
      'model_reasoning_effort="medium"',
      'model_provider="codey_router"',
      `model_catalog_json=${JSON.stringify(catalogPath)}`,
      `model_providers.codey_router={name="probe",base_url="http://127.0.0.1:${server.address().port}/v1",wire_api="responses",requires_openai_auth=false,request_max_retries=0,stream_max_retries=0}`,
    ];
    const start = async (wrapped) => {
      const child = spawn(wrapped ? binary : native, wrapped ? ["app-server"]
        : ["app-server", ...overrides.flatMap((value) => ["-c", value])], {
        env: wrapped ? { ...env, CODEY_CODEX_CLI_WRAPPER_TARGET: native,
          CODEY_CODEX_CLI_WRAPPER_OVERRIDES: JSON.stringify(overrides),
          CODEY_CODEX_CLI_NATIVE_RESUME_URL: `${loopback}/v1/native/test` } : env,
        stdio: ["pipe", "pipe", "pipe"],
      });
      const messages = [];
      let stderr = "";
      child.stderr.on("data", (chunk) => { stderr = (stderr + chunk).slice(-8000); });
      const reader = createInterface({ input: child.stdout });
      reader.on("line", (line) => messages.push(JSON.parse(line)));
      const waitFor = async (predicate) => {
        const deadline = Date.now() + 15_000;
        while (Date.now() < deadline) {
          const message = messages.find(predicate);
          if (message) return message;
          assert.equal(child.exitCode, null, stderr);
          await new Promise((done) => setTimeout(done, 10));
        }
        assert.fail(`Native app-server response timeout: ${stderr}`);
      };
      let id = 0;
      const call = async (method, params) => {
        const requestId = ++id;
        child.stdin.write(`${JSON.stringify({ id: requestId, method, params })}\n`);
        const response = await waitFor((message) => message.id === requestId);
        assert.equal(response.error, undefined, JSON.stringify(response.error));
        return response.result;
      };
      const client = { call, waitFor, child, async stop() {
        if (child.exitCode !== null || child.signalCode !== null) return;
        const exited = once(child, "close");
        child.stdin.end();
        const timer = setTimeout(() => child.kill("SIGTERM"), 5000);
        await exited;
        clearTimeout(timer);
      } };
      clients.push(client);
      await call("initialize", { clientInfo: { name: "codey-test", version: "1" },
        capabilities: { experimentalApi: true } });
      child.stdin.write('{"method":"initialized"}\n');
      return client;
    };
    const first = await start(true);
    const createHistory = async (model, effort = "medium") => {
      const result = await first.call("thread/start", {
        model, cwd: home, approvalPolicy: "never", sandbox: "read-only",
        config: { model_reasoning_effort: effort },
      });
      const threadId = result.thread.id;
      const { turn } = await first.call("turn/start", {
        threadId, input: [{ type: "text", text: "Synthetic persistence test", text_elements: [] }],
      });
      await first.waitFor((message) => message.method === "turn/completed"
        && message.params?.threadId === threadId && message.params?.turn?.id === turn.id);
      return threadId;
    };
    const selectedThread = await createHistory(defaultModel);
    await first.call("thread/settings/update", { threadId: selectedThread, model: selectedModel });
    await first.waitFor((message) => message.method === "thread/settings/updated"
      && message.params?.threadId === selectedThread
      && message.params?.threadSettings?.model === selectedModel);
    await first.call("thread/settings/update", { threadId: selectedThread, effort: "high" });
    await first.waitFor((message) => message.method === "thread/settings/updated"
      && message.params?.threadId === selectedThread && message.params?.threadSettings?.effort === "high");
    assert.equal(JSON.parse(await readFile(join(home, "codey-session-models", `${selectedThread}.json`))).model,
      selectedModel, "successful unsent selection must be on disk before its notification is forwarded");
    assert.equal(JSON.parse(await readFile(join(home, "codey-session-models", `${selectedThread}.json`))).reasoning_effort,
      "high", "effort-only successful changes must be persisted before forwarding");
    await first.call("thread/settings/update", { threadId: selectedThread, model: null, effort: null });
    const unchanged = await first.call("thread/resume", { threadId: selectedThread, model: null,
      config: { model: defaultModel } });
    assert.equal(unchanged.thread.model, selectedModel, "null model updates preserve the current selection");
    assert.equal(unchanged.reasoningEffort, "high", "null effort updates preserve the current selection");
    await first.call("thread/unsubscribe", { threadId: selectedThread });
    const reopened = await first.call("thread/resume", { threadId: selectedThread, model: null,
      config: { model: defaultModel, model_reasoning_effort: "medium" } });
    assert.equal(reopened.thread.model, selectedModel,
    "closing and reopening a session also restores its confirmed choice");
    assert.equal(reopened.reasoningEffort, "high", "closing and reopening retains the unsent effort change");
    const historyThread = await createHistory(selectedModel, "low");
    const nativeThread = await createHistory(selectedModel, "high");
    await first.stop();
    await rm(join(home, "codey-session-models", `${historyThread}.json`), { force: true });

    // 原生恢复现在也会写入 thread_settings_applied。它是一次新选择，不能用来模拟只有索引过期。
    const unwrapped = await start(false);
    for (const threadId of [selectedThread, historyThread]) {
      const result = await unwrapped.call("thread/resume", { threadId, model: null });
      assert.equal(result.thread.model, selectedModel);
      assert.equal(result.reasoningEffort, threadId === selectedThread ? "high" : "low");
    }
    const reset = await unwrapped.call("thread/resume", {
      threadId: nativeThread, model: null, config: { model: defaultModel },
    });
    assert.equal(reset.thread.model, defaultModel);
    assert.equal(reset.reasoningEffort, "medium");
    // 在未经过 Codey 的 CLI 里创建一条真正绑定内置 openai 的对话。
    const original = await unwrapped.call("thread/start", {
      model: source.slug, modelProvider: "openai", cwd: home, approvalPolicy: "never", sandbox: "read-only",
      config: { openai_base_url: `${loopback}/original` },
    });
    const threadId = original.thread.id;
    assert.equal(original.thread.modelProvider, "openai");
    await unwrapped.call("thread/inject_items", {
      threadId, items: [{ type: "message", role: "user", content: [{ type: "input_text", text: "test" }] }],
    });
    await unwrapped.call("thread/settings/update", { threadId, model: source.slug, effort: "high" });
    await unwrapped.stop();

    // 仅修改临时索引，保留真实 CLI 写入的会话记录。
    const { DatabaseSync } = await import("node:sqlite");
    const db = new DatabaseSync(join(home, "state_5.sqlite"));
    try {
      const stale = db.prepare("UPDATE threads SET model=?, reasoning_effort=? WHERE id IN (?, ?)");
      assert.equal(stale.run(defaultModel, "medium", selectedThread, historyThread).changes, 2);
    } finally {
      db.close();
    }

    const restarted = await start(true);
    const { thread: saved } = await restarted.call("thread/read", { threadId, includeTurns: false });
    assert.ok(saved.path);
    const restored = await restarted.call("thread/resume", {
      threadId, history: null, path: saved.path, model: null, modelProvider: null, excludeTurns: true,
      config: { model: defaultModel, model_reasoning_effort: "medium" },
    });
    assert.equal(restored.thread.modelProvider, "openai");
    assert.equal(restored.model, officialModel);
    assert.equal(restored.thread.model, officialModel);
    assert.equal(restored.reasoningEffort, "high");
    const { data: available } = await restarted.call("model/list", { modelProvider: restored.thread.modelProvider });
    for (const model of [officialModel, selectedModel]) {
      assert.ok(available.some((entry) => entry.model === model && !entry.hidden), `${model} must be selectable`);
    }
    await restarted.call("thread/settings/update", { threadId, model: selectedModel });
    const switched = await restarted.call("thread/read", { threadId });
    assert.equal(switched.thread.model, selectedModel);
    requests.length = 0;
    interruptTarget = "/v1/native/test/responses";
    const { turn } = await restarted.call("turn/start", { threadId, input: [{ type: "text", text: "continue" }] });
    await restarted.waitFor(() => requests.includes(interruptTarget));
    await restarted.call("turn/interrupt", { threadId, turnId: turn.id });
    const completed = await restarted.waitFor((event) => event.method === "turn/completed" && event.params.turn.id === turn.id);
    assert.equal(completed.params.turn.status, "interrupted");
    interruptTarget = null;
    await restarted.call("thread/unsubscribe", { threadId });
    const switchedAgain = await restarted.call("thread/resume", { threadId, path: saved.path, model: null });
    assert.equal(switchedAgain.thread.model, selectedModel);
    assert.equal(switchedAgain.thread.modelProvider, "openai");
    for (const threadId of [selectedThread, historyThread]) {
      const result = await restarted.call("thread/resume", { threadId, model: null,
        config: { model: defaultModel, model_reasoning_effort: "medium" } });
      assert.equal(result.model, selectedModel);
      assert.equal(result.thread.model, selectedModel, "selector reads nested thread.model");
      assert.equal(result.reasoningEffort, threadId === selectedThread ? "high" : "low",
        "restore effort with its model even when UI copies the global default");
    }
    const newer = await restarted.call("thread/resume", { threadId: nativeThread, model: null });
    assert.equal(newer.thread.model, defaultModel, "a newer native setting wins over older Codey selections");
    assert.equal(newer.reasoningEffort, "medium");
    const fresh = await restarted.call("thread/start", { cwd: home, approvalPolicy: "never", sandbox: "read-only" });
    assert.equal(fresh.thread.model, defaultModel, "restoring a session must not change the default");
    assert.equal(fresh.reasoningEffort, "medium", "restoring effort must not change new-session defaults");
    await restarted.call("thread/settings/update", { threadId: selectedThread, effort: "xhigh" });
    assert.equal((await restarted.call("thread/resume", { threadId: historyThread, model: null })).reasoningEffort,
      "low", "effort changes must stay isolated by session");
    await restarted.call("thread/settings/update", { threadId: selectedThread, model: defaultModel });
    assert.equal((await restarted.call("thread/resume", { threadId: selectedThread, model: null })).thread.model,
      defaultModel, "same-process resume preserves the current unsent selection");
    assert.equal((await restarted.call("thread/resume", { threadId: historyThread, model: null })).thread.model,
      selectedModel, "changing one session must not affect another");
  } finally {
    for (const client of clients) await client.stop();
    await new Promise((done) => server.close(done));
    await rm(home, { recursive: true, force: true });
  }
});
