import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import { isDeepStrictEqual } from "node:util";

import { FakeElementCore, liveCollection } from "./helpers/fake-element.mjs";

const MODEL_CONFIG_ID = "107580212";

const mixedCompactionCatalog = {
  status: "ok", models: ["local/shared", "remote/shared", "gpt-6-astra"],
  default_model: "local/shared",
  model_metadata: [
    { model: "local/shared", source_model: "shared", route_provider_id: "local", provider_id: "codey_router", supports_remote_compaction: false },
    { model: "remote/shared", source_model: "shared", route_provider_id: "remote", provider_id: "codey_router", supports_remote_compaction: true },
    { model: "gpt-6-astra", source_model: "gpt-6-astra", route_provider_id: "openai", provider_id: "codey_router", supports_remote_compaction: true, official_account: true },
  ],
};
const compactionRequest = (method, params, id = method) => ({ type: "mcp-request", request: { id, method, params } });

test("third-party classification requires a current local catalog route and excludes official routes", async () => {
  const catalog = {
    status: "ok",
    models: ["third/shared", "other/shared", "bare-third", "unrouted", "official/model", "codey-official-account-test/model", "openai/model"],
    default_model: "third/shared",
    model_metadata: [
      { model: "bare-third", provider_id: "codey_router", route_provider_id: "third", source_model: "bare-third" },
      { model: "official/model", provider_id: "codey_router", route_provider_id: "official", source_model: "model", official_account: true },
    ],
  };
  const storage = memoryStorage();
  const runtime = await loadPatch(catalog, [statsigClient()], { storage });
  const snapshot = runtime.patch.snapshot();
  const bindingBefore = storage.getItem("codey.thread-route-bindings.v1");
  for (const model of ["third/shared", "other/shared", "bare-third"]) {
    assert.equal(runtime.patch.isThirdPartyModel({ hostId: "local", model }), true, model);
    assert.equal(runtime.patch.isThirdPartyModel({ hostId: "remote", model }), false, model);
    assert.equal(runtime.patch.isThirdPartyModel({ model }), false, model);
  }
  for (const model of ["official/model", "codey-official-account-test/model", "openai/model", "unrouted", "shared", "missing/model", "", "  ", null, 1]) {
    assert.equal(runtime.patch.isThirdPartyModel({ hostId: "local", model }), false, String(model));
  }
  assert.equal(runtime.patch.isThirdPartyModel(), false);
  assert.deepEqual(runtime.patch.snapshot(), snapshot);
  assert.equal(storage.getItem("codey.thread-route-bindings.v1"), bindingBefore);
  catalog.models = ["other/shared"];
  catalog.default_model = "other/shared";
  await runtime.patch.refresh();
  assert.equal(runtime.patch.isThirdPartyModel({ hostId: "local", model: "third/shared" }), false);
  assert.equal(runtime.patch.isThirdPartyModel({ hostId: "local", model: "other/shared" }), true);
  runtime.patch.dispose();
  assert.equal(runtime.patch.isThirdPartyModel({ hostId: "local", model: "other/shared" }), false);
});

test("official route provider ids resolve only for official routes", async () => {
  const catalog = {
    status: "ok",
    models: ["third/model", "codey-official-account-b/gpt", "official/model", "unrouted"],
    default_model: "third/model",
    model_metadata: [
      { model: "codey-official-account-b/gpt", provider_id: "codey_router", route_provider_id: "codey-official-account-b", source_model: "gpt", official_account: true },
      { model: "official/model", provider_id: "codey_router", route_provider_id: "official", source_model: "model", official_account: true },
    ],
  };
  const runtime = await loadPatch(catalog, [statsigClient()]);
  assert.equal(
    runtime.patch.officialRouteProviderId({ hostId: "local", model: "codey-official-account-b/gpt" }),
    "codey-official-account-b",
  );
  assert.equal(
    runtime.patch.officialRouteProviderId({ hostId: "local", model: "official/model" }),
    "official",
  );
  for (const [context, expected] of [
    [{ hostId: "local", model: "third/model" }, ""],
    [{ hostId: "local", model: "unrouted" }, ""],
    [{ hostId: "local", model: "missing/model" }, ""],
    [{ hostId: "remote", model: "official/model" }, ""],
    [{ model: "official/model" }, ""],
    [{ hostId: "local" }, ""],
    [{ hostId: "local", model: "" }, ""],
  ]) {
    assert.equal(runtime.patch.officialRouteProviderId(context), expected, JSON.stringify(context));
  }
  runtime.patch.dispose();
});

test("the catalog forwards official send bypass ids to the quota unlock helper", async () => {
  const catalog = {
    status: "ok",
    models: ["codey-official-account-b/gpt"],
    default_model: "codey-official-account-b/gpt",
    official_send_bypass_provider_ids: ["codey-official-account-b"],
    model_metadata: [
      { model: "codey-official-account-b/gpt", provider_id: "codey_router", route_provider_id: "codey-official-account-b", source_model: "gpt", official_account: true },
    ],
  };
  const received = [];
  const runtime = await loadPatch(catalog, [statsigClient()], {
    beforeInstall({ window }) {
      window.__codeyQuotaUnlock = {
        setOfficialSendBypass(ids) { received.push([...ids]); return ids.length; },
      };
    },
  });
  await runtime.patch.refresh();
  assert.deepEqual(received.at(-1), ["codey-official-account-b"]);
  assert.deepEqual(runtime.patch.officialSendBypassProviderIds(), ["codey-official-account-b"]);
  await runtime.patch.setCatalog({ ...catalog, official_send_bypass_provider_ids: [] });
  assert.deepEqual(received.at(-1), []);
  assert.deepEqual(runtime.patch.officialSendBypassProviderIds(), []);
  runtime.patch.dispose();
});

test("third-party classification is disabled before catalog load and in native selection mode", async () => {
  const catalog = { status: "ok", models: ["third/model"], default_model: "third/model" };
  const pending = await loadPatch(catalog, [statsigClient()], { bridgeReady: false });
  assert.equal(pending.patch.isThirdPartyModel({ hostId: "local", model: "third/model" }), false);
  pending.connectBridge();
  await pending.patch.refresh();
  assert.equal(pending.patch.isThirdPartyModel({ hostId: "local", model: "third/model" }), true);
  pending.patch.dispose();
  const native = await loadPatch({ ...catalog, native_selection_only: true }, [statsigClient()], { nativeSelectionOnly: true });
  assert.equal(native.patch.isThirdPartyModel({ hostId: "local", model: "third/model" }), false);
  native.patch.dispose();
});

test("all routes use the single router for new and forked threads, including legacy metadata", async () => {
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()]);
  for (const method of ["thread/start", "thread/fork"]) {
    for (const model of ["local/shared", "remote/shared", "gpt-6-astra", "unknown/shared"]) {
      const routed = runtime.patch.rewriteOutgoingMessage(compactionRequest(method, { model }));
      assert.equal(routed.request.params.modelProvider, "codey_router");
    }
  }
  runtime.patch.dispose();
});

test("an explicit false capability overrides a stale remote provider hint", async () => {
  const catalog = { ...mixedCompactionCatalog, model_metadata: mixedCompactionCatalog.model_metadata.map((entry) => (
    entry.route_provider_id === "remote" ? { ...entry, supports_remote_compaction: false } : entry
  )) };
  const runtime = await loadPatch(catalog, [statsigClient()]);
  for (const method of ["thread/start", "thread/fork"]) {
    const routed = runtime.patch.rewriteOutgoingMessage(compactionRequest(method, { model: "remote/shared" }));
    assert.equal(routed.request.params.modelProvider, "codey_router");
  }
  runtime.patch.dispose();
});

test("ensureRequestGate verifies hosted manager or native selection mode without eagerly loading session tools", async () => {
  const bridgePaths = [];
  let win = null;
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
    beforeInstall({ window }) {
      win = window;
      const orig = window.__codexSessionDeleteBridge;
      if (orig) {
        window.__codexSessionDeleteBridge = (path, ...rest) => {
          bridgePaths.push(path);
          return orig(path, ...rest);
        };
      }
    },
  });
  await assert.rejects(runtime.patch.ensureRequestGate(), /模型请求校验尚未就绪/);
  assert.equal(bridgePaths.includes("/internal/codey/session-tools/load"), false);

  win.__codeyAppServerManagerHosted = true;
  assert.equal(await runtime.patch.ensureRequestGate(), true);
  delete win.__codeyAppServerManagerHosted;

  runtime.patch.dispose();
  await assert.rejects(runtime.patch.ensureRequestGate(), /已重新加载/);

  const nativeRuntime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
    nativeSelectionOnly: true,
  });
  assert.equal(await nativeRuntime.patch.ensureRequestGate(), true);
  nativeRuntime.patch.dispose();
});

test("unknown model-less forks do not inherit the remote default route", async () => {
  for (const modelProvider of ["codey_router", "codey_router_remote"]) {
    const runtime = await loadPatch({ ...mixedCompactionCatalog, default_model: "gpt-6-astra" }, [statsigClient()]);
    const routed = runtime.patch.rewriteOutgoingMessage(compactionRequest("thread/fork", {
      threadId: "unknown", modelProvider,
    }));
    assert.equal(Object.hasOwn(routed.request.params, "model"), false);
    assert.equal(routed.request.params.modelProvider, "codey_router");
    runtime.patch.dispose();
  }
});

function compatibilityResumeResult(threadId, overrides = {}) {
  return {
    modelProvider: "openai", codeyRuntimeModelProvider: "codey_router",
    thread: { id: threadId, model: "gpt-6-astra", modelProvider: "openai" },
    ...overrides,
  };
}

test("the source result hook restores marked compatibility resumes before promise consumers run", async () => {
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()]);
  const threadId = "source-thread/resume";
  const original = Object.freeze(compatibilityResumeResult(threadId));
  const result = runtime.patch.rewriteIncomingResult("thread/resume", original, "local");
  assert.equal(result.modelProvider, "codey_router");
  assert.equal(Object.hasOwn(result, "codeyRuntimeModelProvider"), false);
  assert.equal(result.thread, original.thread);
  assert.equal(original.modelProvider, "openai");
  assert.equal(original.codeyRuntimeModelProvider, "codey_router");
  const turn = runtime.patch.rewriteOutgoingMessage(compactionRequest("turn/start", { threadId, model: "gpt-6-astra" }));
  assert.equal(runtime.patch.isBlockedOutgoingMessage(turn), false, "the guard sees the carrier before the response event");
  runtime.patch.dispose();
});

test("unmarked, mismatched and remote compatibility replies do not relax provider protection", async () => {
  for (const [overrides, hostId] of [
    [{ codeyRuntimeModelProvider: undefined }, "local"],
    [{ codeyRuntimeModelProvider: "unknown-provider" }, "local"],
    [{ modelProvider: "external-provider" }, "local"],
    [{}, "remote-host"],
  ]) {
    const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()]);
    const threadId = "protected-compatibility-thread";
    const original = compatibilityResumeResult(threadId, overrides);
    if (original.codeyRuntimeModelProvider === undefined) delete original.codeyRuntimeModelProvider;
    const sourceResult = runtime.patch.rewriteIncomingResult("thread/resume", original, hostId);
    assert.equal(sourceResult, original);
    runtime.patch.trackOutgoingMessage(compactionRequest("thread/resume", { threadId }, `thread/resume:${threadId}`));
    const message = { id: `thread/resume:${threadId}`, result: original };
    runtime.dispatchWindowEvent("message", { data: { type: "mcp-response", hostId, message } });
    assert.equal(message.result.modelProvider, original.modelProvider);
    const turn = runtime.patch.rewriteOutgoingMessage(compactionRequest("turn/start", { threadId, model: "remote/shared" }));
    assert.equal(runtime.patch.isBlockedOutgoingMessage(turn), true);
    runtime.patch.dispose();
  }
});

test("model/list and thread/list results never restore a thread carrier", async () => {
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()]);
  const threadId = "late-compatibility-thread";
  const listed = runtime.patch.rewriteIncomingResult("model/list", compatibilityResumeResult("model-list-thread"), "local");
  assert.equal(listed.modelProvider, "openai", "model/list never restores a thread carrier");
  const listTurn = runtime.patch.rewriteOutgoingMessage(compactionRequest("turn/start", { threadId: "model-list-thread", model: "remote/shared" }));
  assert.equal(runtime.patch.isBlockedOutgoingMessage(listTurn), true, "model/list markers cannot confirm a router carrier");
  const history = runtime.patch.rewriteIncomingResult("thread/list", {
    modelProvider: "openai", codeyRuntimeModelProvider: "codey_router",
    data: [{ id: threadId, model: "gpt-6-astra", modelProvider: "openai" }],
  }, "local");
  assert.equal(history.modelProvider, "openai");
  assert.equal(history.data[0].modelProvider, "openai");
  const historyTurn = runtime.patch.rewriteOutgoingMessage(compactionRequest("turn/start", { threadId, model: "remote/shared" }));
  assert.equal(runtime.patch.isBlockedOutgoingMessage(historyTurn), true, "thread/list markers cannot confirm a router carrier");
  runtime.patch.dispose();
});

test("a resume request without confirmed provider evidence keeps the thread blocked", async () => {
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()]);
  runtime.patch.rewriteOutgoingMessage(compactionRequest("thread/resume", { threadId: "unknown", model: "remote/shared" }));
  const turn = runtime.patch.rewriteOutgoingMessage(compactionRequest("turn/start", { threadId: "unknown", model: "remote/shared" }));
  assert.equal(runtime.patch.isBlockedOutgoingMessage(turn), true);
  runtime.patch.dispose();
});

test("non-Codey providers still require migration before route changes", async () => {
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()]);
  for (const modelProvider of ["openai", "external-provider"]) {
    for (const method of ["thread/settings/update", "turn/start"]) {
      const changed = runtime.patch.rewriteOutgoingMessage(compactionRequest(method, {
        threadId: modelProvider, model: "remote/shared", modelProvider,
      }));
      assert.equal(runtime.patch.isBlockedOutgoingMessage(changed), true);
      const blockedKey = Object.getOwnPropertySymbols(changed.request.params).find((key) => (
        key.description === "codeyBlockedProviderRequest"
      ));
      assert.equal(changed.request.params[blockedKey].reason, "provider_migration_required");
      assert.equal(changed.request.params[blockedKey].targetProviderId, "codey_router");
    }
  }
  runtime.patch.dispose();
});

let patchRunnersPromise = null;
function getPatchRunners() {
  patchRunnersPromise ??= Promise.all([
    readFile(new URL("../public/codey-bridge.js", import.meta.url), "utf8"),
    readFile(new URL("../public/model-whitelist-inject.js", import.meta.url), "utf8"),
  ]).then((sources) =>
    sources.map((code) => Function("window", "document", "globalThis", "console", code)),
  );
  return patchRunnersPromise;
}

async function loadPatch(
  catalogResponse,
  clients,
  { bridgeReady = true, queryClient = null, reactModelState = null, documentBody = null, storage = null, nativeSelectionOnly = false, requestClient = null, cachedRequestClient = null, portableBridge = null, sessionModelBridge = null, beforeInstall = null } = {},
) {
  const [runBridgeScript, runModelWhitelistScript] = await getPatchRunners();
  let nextTimer = 0;
  const timers = new Map();
  const timerDelays = new Map();
  const windowListeners = new Map();
  const documentListeners = new Map();
  const mutationObserverInstalls = [];
  const dispatchedEvents = [];
  const selectorScanCounts = new Map();
  const elementQueryCounts = new Map();
  let wildcardScanCount = 0;
  const body = documentBody || {};
  if (queryClient) {
    body.__reactFiber$codeyTest = {
      memoizedProps: {
        queryClient,
        reactModelState,
      },
    };
  }
  const head = documentBody ? new FakeElementCore("head") : null;
  const documentElement = documentBody ? new FakeElementCore("html") : {};
  const allDocumentRoots = () => [head, body, documentElement].filter(Boolean);
  const document = {
    body,
    documentElement,
    head,
    createElement(tagName) {
      return documentBody ? new FakeElementCore(tagName) : null;
    },
    getElementById() {
      return allDocumentRoots()
        .map((root) => root.querySelector?.("[id]"))
        .find(Boolean) || null;
    },
    querySelectorAll(selector) {
      if (selector === "*") wildcardScanCount += 1;
      if (!documentBody) return [];
      selectorScanCounts.set(selector, (selectorScanCounts.get(selector) || 0) + 1);
      return body.querySelectorAll(selector);
    },
    addEventListener(name, listener) {
      const listeners = documentListeners.get(name) || new Set();
      listeners.add(listener);
      documentListeners.set(name, listeners);
    },
    removeEventListener(name, listener) {
      documentListeners.get(name)?.delete(listener);
    },
  };
  const bridge = async (path, params, bridgeOptions) => {
    if (path === "/session/model") return sessionModelBridge ? sessionModelBridge(params) : { status: "error" };
    if (path.startsWith("/session/portable-compaction/")) return portableBridge ? portableBridge(path, params, bridgeOptions) : { status: "ok", required: false };
    assert.equal(path, "/codex-model-catalog");
    return typeof catalogResponse === "function"
      ? catalogResponse()
      : catalogResponse;
  };
  const window = {
    __codeyNativeModelSelectionOnly: nativeSelectionOnly,
    CustomEvent: class CustomEvent {
      constructor(type, init = {}) {
        this.type = type;
        this.detail = init.detail;
      }
    },
    __STATSIG__: {
      firstInstance: clients[0],
      instances: Object.fromEntries(clients.slice(1).map((client, index) => [index, client])),
    },
    addEventListener(name, listener) {
      const listeners = windowListeners.get(name) || new Set();
      listeners.add(listener);
      windowListeners.set(name, listeners);
    },
    removeEventListener(name, listener) {
      windowListeners.get(name)?.delete(listener);
    },
    setTimeout(callback, delay) {
      nextTimer += 1;
      timers.set(nextTimer, callback);
      timerDelays.set(nextTimer, delay);
      return nextTimer;
    },
    clearTimeout(id) {
      timers.delete(id);
      timerDelays.delete(id);
    },
    dispatchEvent(event) {
      dispatchedEvents.push(event);
      for (const listener of windowListeners.get(event?.type) || []) {
        listener(event);
      }
      return true;
    },
    MutationObserver: class MutationObserver {
      constructor(callback) {
        this.callback = callback;
        this.disconnected = false;
      }

      observe(target, options) {
        mutationObserverInstalls.push({
          callback: this.callback,
          observer: this,
          options,
          target,
        });
      }

      disconnect() {
        this.disconnected = true;
      }
    },
  };
  if (storage) window.localStorage = storage;
  const activeClient = cachedRequestClient || requestClient;
  if (activeClient) window.__codeyAppServerRequestClients = new Map([["local", activeClient]]);
  if (bridgeReady) window.__codexSessionDeleteBridge = bridge;
  beforeInstall?.({ window, document });
  runBridgeScript(
    window,
    document,
    window,
    { warn() {} },
  );
  const originalDispatchEvent = window.dispatchEvent;
  let trackedBodyChildren = [];
  if (documentBody) {
    trackedBodyChildren = [...body.children];
    Object.defineProperty(body, "children", {
      configurable: true,
      get: () => trackedBodyChildren,
      set: (children) => { trackedBodyChildren = children; },
    });
  }
  runModelWhitelistScript(
    window,
    document,
    window,
    { warn() {} },
  );
  for (const element of documentBody ? allDocumentRoots().flatMap((root) => [root, ...root.querySelectorAll("*")]) : []) {
    for (const method of ["querySelector", "querySelectorAll"]) {
      const original = element[method];
      if (typeof original !== "function") continue;
      element[method] = function (selector) {
        elementQueryCounts.set(element, new Map(elementQueryCounts.get(element) || []));
        const bySelector = elementQueryCounts.get(element);
        bySelector.set(selector, (bySelector.get(selector) || 0) + 1);
        return original.call(this, selector);
      };
    }
  }
  const patch = window.__codeyModelWhitelistPatch;
  if (bridgeReady) await patch.refresh();
  return {
    patch,
    async reload() {
      runModelWhitelistScript(
        window, document, window, { warn() {} },
      );
      const nextPatch = window.__codeyModelWhitelistPatch;
      await nextPatch.refresh();
      return nextPatch;
    },
    dispatchWasWrapped() { return window.dispatchEvent !== originalDispatchEvent; },
    connectBridge() {
      window.__codexSessionDeleteBridge = bridge;
    },
    dispatchWindowEvent(name, event) {
      window.dispatchEvent({ ...event, type: name });
    },
    dispatchDocumentEvent(name, event = {}) {
      for (const listener of documentListeners.get(name) || []) {
        listener({ ...event, type: name });
      }
    },
    dispatchedEvents() {
      return [...dispatchedEvents];
    },
    wildcardScanCount() {
      return wildcardScanCount;
    },
    selectorScanCount(selector) {
      return selectorScanCounts.get(selector) || 0;
    },
    elementQueryCount(element, selector) {
      return elementQueryCounts.get(element)?.get(selector) || 0;
    },
    recordElementQuery(element, selector) {
      const bySelector = elementQueryCounts.get(element) || new Map();
      bySelector.set(selector, (bySelector.get(selector) || 0) + 1);
      elementQueryCounts.set(element, bySelector);
    },
    trackElementQueries(...elements) {
      for (const element of elements) {
        for (const method of ["querySelector", "querySelectorAll"]) {
          const original = element?.[method];
          if (typeof original !== "function") continue;
          element[method] = function (selector) {
            const bySelector = elementQueryCounts.get(element) || new Map();
            bySelector.set(selector, (bySelector.get(selector) || 0) + 1);
            elementQueryCounts.set(element, bySelector);
            return original.call(this, selector);
          };
        }
      }
    },
    mutationObserverInstalls() {
      return mutationObserverInstalls;
    },
    mutationObserverOptions() {
      return mutationObserverInstalls.map((install) => install.options);
    },
    dispatchObserverMutations(target, mutations) {
      for (const install of mutationObserverInstalls) {
        if (install.observer.disconnected || install.target !== target) continue;
        install.callback(mutations);
      }
    },
    async runNextTimer() {
      const next = timers.entries().next().value;
      assert.ok(next, "a retry timer should be pending");
      const [id, callback] = next;
      timers.delete(id);
      timerDelays.delete(id);
      callback();
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    },
    async runTimer(delay) {
      const next = [...timers].find(([id]) => timerDelays.get(id) === delay);
      assert.ok(next, `a ${delay}ms timer should be pending`);
      const [id, callback] = next;
      timers.delete(id);
      timerDelays.delete(id);
      callback();
      await new Promise(setImmediate);
    },
    async runPendingTimers() {
      for (const [id, callback] of [...timers]) {
        if (!timers.delete(id)) continue;
        timerDelays.delete(id);
        callback();
        await new Promise(setImmediate);
      }
    },
    async runTimers(delay) {
      for (let round = 0; round < 16; round += 1) {
        const next = [...timers].find(([id]) => timerDelays.get(id) === delay);
        if (!next) return;
        const [id, callback] = next;
        timers.delete(id);
        timerDelays.delete(id);
        callback();
        await new Promise(setImmediate);
      }
      assert.fail(`more than 16 ${delay}ms timers remained pending`);
    },
    timerCount() {
      return timers.size;
    },
    portableQueueCount() { return window.__codeyPortableCompactionQueues?.size || 0; },
    setWindowValue(name, value) { window[name] = value; },
  };
}

function modelConfig(models, defaultModel) {
  return {
    value: {
      available_models: models,
      default_model: defaultModel,
      untouched: true,
    },
  };
}

function memoryStorage() {
  const values = new Map();
  let writes = 0;
  return {
    getItem(key) {
      return values.has(key) ? values.get(key) : null;
    },
    setItem(key, value) {
      writes += 1;
      values.set(key, String(value));
    },
    writeCount() {
      return writes;
    },
  };
}

function statsigClient(initialModels = ["gpt-5.6-sol", "gpt-5.3-codex"]) {
  const memo = modelConfig(initialModels, "gpt-5.4");
  const external = modelConfig(initialModels, "gpt-5.4");
  const internal = modelConfig(initialModels, "gpt-5.4");
  const events = [];
  return {
    memo,
    external,
    internal,
    events,
    _memoCache: {
      [`c|${MODEL_CONFIG_ID}`]: memo,
    },
    _store: {
      _valuesForExternalUse: {
        dynamic_configs: {
          [MODEL_CONFIG_ID]: external,
        },
      },
      _values: {
        _values: {
          dynamic_configs: {
            [MODEL_CONFIG_ID]: internal,
          },
        },
      },
    },
    getDynamicConfig(name) {
      return name === MODEL_CONFIG_ID
        ? modelConfig(initialModels, "gpt-5.4")
        : { value: { available_models: ["unrelated-model"] } };
    },
    $emt(event) {
      events.push(event);
    },
  };
}

function modelDescriptor(model, isDefault = false) {
  return {
    model,
    id: model,
    displayName: model,
    hidden: false,
    isDefault,
    defaultReasoningEffort: "medium",
    supportedReasoningEfforts: [{
      reasoningEffort: "medium",
      description: "medium effort",
    }],
  };
}

function activeModelQueryClient(initialModels) {
  const queryKey = ["models", "list", "local", "apikey", 100];
  const entries = new Map([[
    JSON.stringify(queryKey),
    {
      queryKey,
      data: {
        data: initialModels.map((model, index) => modelDescriptor(model, index === 0)),
        nextCursor: null,
      },
    },
  ]]);
  let invalidations = 0;
  const listeners = new Set();
  return {
    get invalidations() {
      return invalidations;
    },
    getQueriesData({ queryKey: prefix }) {
      return [...entries.values()]
        .filter((entry) => prefix.every((value, index) => entry.queryKey[index] === value))
        .map((entry) => [entry.queryKey, entry.data]);
    },
    setQueryData(queryKeyValue, value) {
      const entry = entries.get(JSON.stringify(queryKeyValue));
      assert.ok(entry, "the active model query should exist");
      entry.data = typeof value === "function" ? value(entry.data) : value;
      for (const listener of listeners) listener(entry.data);
    },
    async invalidateQueries({ queryKey: prefix }) {
      assert.deepEqual(prefix, ["models", "list"]);
      invalidations += 1;
    },
    models() {
      return entries.get(JSON.stringify(queryKey)).data.data.map((model) => model.model);
    },
    result() {
      return entries.get(JSON.stringify(queryKey)).data;
    },
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    model(modelName) {
      return entries
        .get(JSON.stringify(queryKey))
        .data
        .data
        .find((model) => model.model === modelName);
    },
  };
}

test("native third-party selection notifies mounted pickers without mutating shared React query results", async () => {
  const upstreamModels = [
    "MiniMax-M2.7-highspeed", "claude-haiku-4-5", "claude-haiku-4-5-20251001",
    "claude-opus-4-6", "claude-opus-4-7", "claude-opus-4-8", "claude-opus-5",
    "claude-sonnet-4-5", "claude-sonnet-4-6", "gpt-5.3-codex", "gpt-5.3-codex-spark",
    "gpt-5.4", "gpt-5.4-mini", "gpt-5.5", "kimi-k2.5", "kimi-k2.6",
  ];
  const selectedModels = ["claude-opus-4-8", "claude-opus-5", "gpt-5.4", "gpt-5.4-mini", "gpt-5.5"];
  const queryClient = activeModelQueryClient(upstreamModels);
  const sharedReactResult = queryClient.result();
  let renderedModels = sharedReactResult.data.map(model => model.model);
  let notifications = 0;
  queryClient.subscribe(result => {
    notifications++;
    renderedModels = result.data.map(model => model.model);
  });
  const runtime = await loadPatch({
    status: "ok", native_selection_only: true,
    models: selectedModels, default_model: "gpt-5.5",
  }, [statsigClient()], {
    queryClient, reactModelState: sharedReactResult, nativeSelectionOnly: true,
  });
  assert.equal(notifications, 1, "the mounted picker must receive a cache update notification");
  assert.deepEqual(renderedModels, selectedModels);
  assert.deepEqual(sharedReactResult.data.map(model => model.model), upstreamModels);
  assert.notEqual(queryClient.result(), sharedReactResult);
  assert.equal(runtime.patch.delivery().reactContainers, 0);
  runtime.patch.dispose();
});

test("adding GPT-6 on routed models notifies the mounted picker without mutating shared results", async () => {
  const originalModels = ["gpt-5.6-sol"];
  const queryClient = activeModelQueryClient(originalModels);
  const sharedReactResult = queryClient.result();
  const runtime = await loadPatch({
    status: "ok", models: originalModels, default_model: originalModels[0],
  }, [statsigClient()], { queryClient, reactModelState: sharedReactResult });
  let renderedModels = queryClient.models();
  let notifications = 0;
  queryClient.subscribe(result => {
    notifications++;
    renderedModels = result.data.map(model => model.model);
  });

  const selectedModels = ["gpt-6-astra", "gpt-5.6-sol"];
  await runtime.patch.setCatalog({
    status: "ok", models: selectedModels, default_model: "gpt-6-astra",
  });

  assert.equal(notifications, 1, "the mounted picker must receive the newly selected model");
  assert.deepEqual(renderedModels, selectedModels);
  assert.deepEqual(sharedReactResult.data.map(model => model.model), originalModels);
  runtime.patch.dispose();
});

test("native selection filters seven models to the five checked without changing requests or native settings", async () => {
  const originalModels = ["gpt-5.6-sol", "gpt-5.6-terra", "gpt-5.6-luna", "gpt-5.5", "gpt-5.4", "gpt-5.4-mini", "gpt-5.3-codex-spark"];
  const selectedModels = originalModels.filter(model => !["gpt-5.4", "gpt-5.3-codex-spark"].includes(model));
  const client = statsigClient(originalModels);
  const queryClient = activeModelQueryClient(originalModels);
  const originalDescriptor = queryClient.model("gpt-5.6-sol");
  originalDescriptor.serviceTiers = ["default"];
  let storageAccesses = 0;
  const runtime = await loadPatch({
    status: "ok", native_selection_only: true,
    models: selectedModels, default_model: "gpt-5.5",
  }, [client], {
    queryClient, nativeSelectionOnly: true,
    storage: { getItem() { storageAccesses++; return null; }, setItem() { storageAccesses++; } },
  });
  assert.deepEqual(queryClient.models(), selectedModels);
  assert.notEqual(queryClient.model("gpt-5.6-sol"), originalDescriptor);
  assert.deepEqual(originalDescriptor.serviceTiers, ["default"]);
  for (const name of selectedModels) {
    assert.ok(queryClient.model(name).serviceTiers.some(tier => tier.id === "priority"));
    assert.ok(queryClient.model(name).additionalSpeedTiers.includes("fast"));
  }
  assert.equal(runtime.dispatchWasWrapped(), false);
  for (const method of ["thread/start", "thread/resume", "thread/fork", "thread/settings/update", "turn/start"]) {
    const request = { type: "mcp-request", request: { method, params: { model: "gpt-5.4", modelProvider: "openai", threadId: "native-thread" } } };
    const before = structuredClone(request);
    assert.equal(runtime.patch.rewriteOutgoingMessage(request), request);
    runtime.patch.trackOutgoingMessage(request);
    assert.deepEqual(request, before);
  }
  assert.equal(storageAccesses, 1, "read historical route bindings once without writing native selections");
  runtime.patch.dispose();
});

test("native selection hot updates and filters later model replies while preserving raw slash model IDs", async () => {
  const client = statsigClient();
  const queryClient = activeModelQueryClient(["gpt-5.6-sol", "gpt-5.5", "org/model-a"]);
  const runtime = await loadPatch({
    status: "ok", native_selection_only: true,
    models: ["gpt-5.6-sol", "gpt-5.5"], default_model: "gpt-5.6-sol",
  }, [client], { queryClient, nativeSelectionOnly: true });
  assert.equal(await runtime.patch.setCatalog({
    status: "ok", native_selection_only: true,
    models: ["gpt-5.5", "org/model-a"], default_model: "gpt-5.5",
  }), true);
  assert.deepEqual(queryClient.models(), ["gpt-5.5", "org/model-a"]);
  assert.equal(queryClient.model("org/model-a").providerId, undefined);
  const rewrittenReply = runtime.patch.rewriteIncomingResult("model/list", {
    data: [modelDescriptor("gpt-5.6-sol"), modelDescriptor("gpt-5.5"), modelDescriptor("org/model-a")],
    nextCursor: null,
  }, "local");
  assert.deepEqual(rewrittenReply.data.map(model => model.model), ["gpt-5.5", "org/model-a"]);
  const turn = { type: "mcp-request", request: { method: "turn/start", params: { model: "org/model-a", modelProvider: "my-native-provider" } } };
  const before = structuredClone(turn);
  assert.equal(runtime.patch.rewriteOutgoingMessage(turn), turn);
  assert.deepEqual(turn, before);
  runtime.patch.dispose();
});

test("native selection leaves Codex unchanged until a usable native catalog is available", async () => {
  const client = statsigClient();
  const queryClient = activeModelQueryClient(["gpt-5.6-sol", "gpt-5.5"]);
  const runtime = await loadPatch({
    status: "not_configured", native_selection_only: true, models: [], default_model: "",
  }, [client], { queryClient, nativeSelectionOnly: true });
  assert.equal(runtime.patch.snapshot().loaded, false);
  assert.deepEqual(queryClient.models(), ["gpt-5.6-sol", "gpt-5.5"]);
  assert.equal(await runtime.patch.setCatalog({ status: "ok", models: ["route/model"], default_model: "route/model" }), false);
  assert.deepEqual(queryClient.models(), ["gpt-5.6-sol", "gpt-5.5"]);
  runtime.patch.dispose();
});

test("native selection clears mounted model lists only when explicitly requested", async () => {
  const client = statsigClient();
  const queryClient = activeModelQueryClient(["gpt-5.6-sol", "gpt-5.5"]);
  const runtime = await loadPatch({
    status: "ok",
    native_selection_only: true,
    clear_models: true,
    models: [],
    default_model: "",
  }, [client], { queryClient, nativeSelectionOnly: true });

  assert.deepEqual(runtime.patch.snapshot(), {
    loaded: true,
    models: [],
    defaultModel: "",
  });
  assert.deepEqual(queryClient.models(), []);
  runtime.patch.dispose();
});

test("native selection blocks model requests while the current provider is disabled", async () => {
  const runtime = await loadPatch({
    status: "ok",
    native_selection_only: true,
    native_model_provider: "disabled-provider",
    clear_models: true,
    models: [],
    default_model: "",
  }, [statsigClient()], { nativeSelectionOnly: true });

  for (const method of [
    "thread/start",
    "thread/resume",
    "thread/fork",
    "thread/settings/update",
    "turn/start",
  ]) {
    const request = runtime.patch.rewriteOutgoingMessage({
      type: "mcp-request",
      request: {
        method,
        params: { threadId: "disabled-thread", model: "stale-model" },
      },
    });
    assert.equal(runtime.patch.isBlockedOutgoingMessage(request), true, method);
    assert.equal(request.request.params.model, "stale-model");
  }
  const clearSelection = {
    type: "mcp-request",
    request: {
      method: "thread/settings/update",
      params: { threadId: "disabled-thread", model: null },
    },
  };
  assert.equal(runtime.patch.rewriteOutgoingMessage(clearSelection), clearSelection);
  runtime.patch.dispose();
});

test("runtime whitelist keeps Spark and removes unsupported channel models", async () => {
  const queryClient = activeModelQueryClient(["gpt-5.6-sol", "gpt-5.3-codex", "gpt-5.6-terra"]);
  const expected = [
    "gpt-5.6-sol",
    "gpt-5.4",
    "gpt-5.3-codex-spark",
    "provider-fast-coder",
  ];
  const { patch } = await loadPatch({
    status: "ok",
    models: expected,
    default_model: "gpt-5.3-codex-spark",
  }, [statsigClient()], { queryClient });

  assert.deepEqual(patch.snapshot(), {
    loaded: true,
    models: expected,
    defaultModel: "gpt-5.3-codex-spark",
  });
  assert.deepEqual(queryClient.models(), expected);
  assert.equal(queryClient.model("gpt-5.3-codex-spark").isDefault, true);
  assert.equal(expected.includes("gpt-5.3-codex"), false);
  assert.equal(expected.includes("gpt-5.6-terra"), false);
  patch.dispose();
});

test("context capability changes update existing model descriptors", async () => {
  const queryClient = activeModelQueryClient(["route/model"]);
  const catalog = { status: "ok", models: ["route/model"], default_model: "route/model", model_metadata: [{ model: "route/model", context_window: 1_000_000, max_context_window: 1_000_000 }] };
  const { patch } = await loadPatch(catalog, [statsigClient()], { queryClient });
  assert.equal(Object.hasOwn(queryClient.model("route/model"), "supports1MContext"), false);
  assert.equal(queryClient.model("route/model").contextWindow, 1_000_000);
  assert.equal(queryClient.model("route/model").maxContextWindow, 1_000_000);
  const customMetadata = { model: "route/model", context_window: 100000, max_context_window: 100000, effective_context_window_percent: 87, auto_compact_token_limit: 80000, codey_context_source: "user_declared" };
  await patch.setCatalog({ ...catalog, model_metadata: [customMetadata] });
  assert.equal(queryClient.model("route/model").contextWindow, 100000);
  assert.equal(queryClient.model("route/model").effectiveContextWindowPercent, 87);
  assert.equal(queryClient.model("route/model").autoCompactTokenLimit, 80000);
  assert.equal(queryClient.model("route/model").contextSource, "user_declared");
  await patch.setCatalog({ ...catalog, model_metadata: [{ ...customMetadata, auto_compact_token_limit: 70000 }] });
  assert.equal(queryClient.model("route/model").autoCompactTokenLimit, 70000);
  await patch.setCatalog({ ...catalog, model_metadata: [{ model: "route/model", context_window: null, max_context_window: null }] });
  assert.equal(queryClient.model("route/model").contextWindow, null);
  assert.equal(queryClient.model("route/model").maxContextWindow, null);
  patch.dispose();
});

test("an explicit refresh hot updates the native model list and default", async () => {
  const queryClient = activeModelQueryClient(["gpt-5.6-sol"]);
  const catalogResponse = {
    status: "ok",
    models: ["gpt-5.6-sol"],
    default_model: "gpt-5.6-sol",
  };
  const { patch } = await loadPatch(catalogResponse, [statsigClient()], { queryClient });

  catalogResponse.models = ["gpt-5.6-sol", "provider-hot-added"];
  catalogResponse.default_model = "provider-hot-added";
  await patch.refresh();

  assert.deepEqual(patch.snapshot(), {
    loaded: true,
    models: ["gpt-5.6-sol", "provider-hot-added"],
    defaultModel: "provider-hot-added",
  });
  assert.deepEqual(queryClient.models(), [
    "gpt-5.6-sol",
    "provider-hot-added",
  ]);
  assert.equal(queryClient.model("provider-hot-added").isDefault, true);
  patch.dispose();
});

test("a backend-pushed catalog updates immediately without a nested bridge request", async () => {
  const client = statsigClient();
  const queryClient = activeModelQueryClient(["gpt-5.6-sol"]);
  const runtime = await loadPatch({
    status: "ok",
    models: ["gpt-5.6-sol"],
    default_model: "gpt-5.6-sol",
  }, [client], { queryClient });
  const { patch } = runtime;

  assert.equal(patch.version, "87");
  assert.equal(await patch.setCatalog({
    status: "ok",
    models: ["gpt-5.6-sol", "provider-hot-pushed"],
    default_model: "provider-hot-pushed",
  }), true);
  assert.deepEqual(patch.snapshot(), {
    loaded: true,
    models: ["gpt-5.6-sol", "provider-hot-pushed"],
    defaultModel: "provider-hot-pushed",
  });
  assert.deepEqual(queryClient.models(), [
    "gpt-5.6-sol",
    "provider-hot-pushed",
  ]);
  assert.ok(queryClient.invalidations > 0);
  assert.deepEqual(patch.delivery(), {
    revision: 2,
    queryClients: 1,
    queryEntries: 1,
    pendingQueryEntries: 0,
    reactContainers: 0,
    responsePatchInstalled: true,
  });

  const rewritten = patch.rewriteIncomingResult("model/list", {
    data: [modelDescriptor("provider-stale")],
    nextCursor: null,
  }, "local");
  assert.deepEqual(
    rewritten.data.map((model) => model.model),
    ["gpt-5.6-sol", "provider-hot-pushed"],
  );
  patch.dispose();
});

test("model list results are patched before the renderer query caches them", async () => {
  const routeModel = "route-mtjqj5wv-t53bc9/glm-5.3-flash";
  const runtime = await loadPatch({
    status: "ok",
    models: ["gpt-5.6-sol", routeModel],
    default_model: "gpt-5.6-sol",
  }, [statsigClient()]);
  const upstream = {
    data: [modelDescriptor("gpt-5.6-sol")],
    nextCursor: null,
  };

  const patched = runtime.patch.rewriteIncomingResult("model/list", upstream);

  assert.deepEqual(
    patched.data.map((model) => model.model),
    ["gpt-5.6-sol", routeModel],
  );
  assert.equal(runtime.patch.rewriteIncomingResult("thread/list", upstream), upstream);
  runtime.patch.dispose();
});

test("explicit unknown thread and turn models are never replaced by a default", async () => {
  const runtime = await loadPatch({
    status: "ok",
    models: ["gpt-5.6-sol", "gpt-5.6-terra"],
    default_model: "gpt-5.6-sol",
  }, [statsigClient()]);

  for (const method of ["thread/start", "thread/resume", "turn/start"]) {
    const rewritten = runtime.patch.rewriteOutgoingMessage({
      type: "mcp-request",
      request: {
        id: method,
        method,
        params: {
          threadId: "stale-thread",
          model: "claude-opus-4-8",
        },
      },
    });
    assert.equal(rewritten.request.params.model, "claude-opus-4-8");
  }
  runtime.patch.dispose();
});

test("route aliases display clearly and dispatch to the selected provider", async () => {
  const queryClient = activeModelQueryClient(["stale-model"]);
  const routeCatalog = {
    status: "ok",
    models: ["route-a/shared-model", "route-b/shared-model"],
    default_model: "route-a/shared-model",
    model_metadata: [
      {
        model: "route-a/shared-model",
        display_name: "主线路 / shared-model",
        route_name: "主线路",
        provider_id: "codey_router",
        source_model: "route-a/shared-model",
        route_provider_id: "route-a",
        upstream_model: "shared-model",
        model_display_name: "shared-model",
      },
      {
        model: "route-b/shared-model",
        display_name: "备用线路 / shared-model",
        route_name: "备用线路",
        provider_id: "codey_router",
        source_model: "route-b/shared-model",
        route_provider_id: "route-b",
        upstream_model: "shared-model",
        model_display_name: "shared-model",
      },
    ],
  };
  const runtime = await loadPatch(routeCatalog, [statsigClient()], { queryClient });

  assert.equal(
    queryClient.model("route-a/shared-model").displayName,
    "主线路 / shared-model",
  );
  assert.equal(queryClient.model("route-a/shared-model").routeName, "主线路");
  assert.equal(queryClient.model("route-a/shared-model").codeyModelName, "shared-model");
  assert.equal(
    queryClient.model("route-b/shared-model").displayName,
    "备用线路 / shared-model",
  );

  const direct = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "route-direct",
      method: "turn/start",
      params: {
        model: "route-b/shared-model",
        responsesapiClientMetadata: { trace: "preserved", codey_route: "stale" },
      },
    },
  });
  assert.deepEqual(direct.request.params, {
    model: "route-b/shared-model",
    responsesapiClientMetadata: { trace: "preserved", codey_route: "route-b" },
  });

  const started = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "route-start",
      method: "thread/start",
      params: { model: "route-a/shared-model" },
    },
  });
  assert.deepEqual(started.request.params, {
    model: "route-a/shared-model",
    modelProvider: "codey_router",
  });

  await runtime.patch.setCatalog({
    ...routeCatalog,
    model_metadata: routeCatalog.model_metadata.map((metadata) =>
      metadata.route_provider_id === "route-b"
        ? { ...metadata, display_name: "灾备线路 / shared-model" }
        : metadata,
    ),
  });
  assert.equal(
    queryClient.model("route-b/shared-model").displayName,
    "灾备线路 / shared-model",
  );

  await runtime.patch.setCatalog({
    status: "ok",
    models: ["route-a/shared-model"],
    default_model: "route-a/shared-model",
    model_metadata: [routeCatalog.model_metadata[0]],
  });
  const deletedRouteRequest = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "deleted-route",
      method: "turn/start",
      params: {
        model: "route-b/shared-model",
        model_provider: "route-b",
      },
    },
  });
  assert.deepEqual(deletedRouteRequest.request.params, {
    model: "route-a/shared-model",
    responsesapiClientMetadata: { codey_route: "route-a" },
  });
  assert.equal(
    runtime.patch.isBlockedOutgoingMessage(deletedRouteRequest),
    false,
    "a recorded alias migrates to the only remaining route serving the same model",
  );
  runtime.patch.dispose();
});

test("thread responses expose the selector alias for unique raw route models", async () => {
  const runtime = await loadPatch({
    status: "ok",
    models: ["relay/gpt-5.5"],
    default_model: "relay/gpt-5.5",
    model_metadata: [{
      model: "relay/gpt-5.5",
      provider_id: "codey_router",
      source_model: "gpt-5.5",
      route_provider_id: "relay",
    }],
  }, [statsigClient()]);
  const result = runtime.patch.rewriteIncomingResult("thread/read", {
    thread: {
      id: "raw-route-thread",
      model: "gpt-5.5",
      modelProvider: "codey_router",
    },
  }, "local");

  assert.equal(result.thread.model, "relay/gpt-5.5");
  runtime.patch.dispose();
});

test("legacy custom-provider thread responses display the matching route alias", async () => {
  const alias = "aihub/gpt-5.6-sol";
  const runtime = await loadPatch({
    status: "ok",
    models: [alias],
    default_model: alias,
    model_metadata: [{
      model: alias,
      route_name: "AIHub",
      provider_id: "custom",
      source_model: "gpt-5.6-sol",
      route_provider_id: "aihub",
      upstream_model: "gpt-5.6-sol",
    }],
  }, [statsigClient()]);
  const result = runtime.patch.rewriteIncomingResult("thread/list", {
    data: [{
      id: "legacy-custom-thread",
      model: "gpt-5.6-sol",
      modelProvider: "custom",
    }],
  }, "local");

  assert.equal(result.data[0].model, alias);
  runtime.patch.dispose();
});

test("legacy custom-provider thread responses do not guess between shared routes", async () => {
  const runtime = await loadPatch({
    status: "ok",
    models: ["route-a/shared-model", "route-b/shared-model"],
    default_model: "route-a/shared-model",
    model_metadata: [
      {
        model: "route-a/shared-model",
        provider_id: "custom",
        source_model: "shared-model",
        route_provider_id: "route-a",
      },
      {
        model: "route-b/shared-model",
        provider_id: "custom",
        source_model: "shared-model",
        route_provider_id: "route-b",
      },
    ],
  }, [statsigClient()]);
  const result = runtime.patch.rewriteIncomingResult("thread/read", {
    thread: {
      id: "ambiguous-custom-thread",
      model: "shared-model",
      modelProvider: "custom",
    },
  }, "local");

  assert.equal(result.thread.model, "shared-model");
  runtime.patch.dispose();
});

test("thread display aliases replace immutable result payloads", async () => {
  const runtime = await loadPatch({
    status: "ok",
    models: ["relay/gpt-5.5"],
    default_model: "relay/gpt-5.5",
    model_metadata: [{
      model: "relay/gpt-5.5",
      provider_id: "codey_router",
      source_model: "gpt-5.5",
      route_provider_id: "relay",
    }],
  }, [statsigClient()]);
  const originalResult = Object.freeze({
    thread: Object.freeze({
      id: "immutable-thread",
      model: "gpt-5.5",
      modelProvider: "codey_router",
    }),
  });
  const rewritten = runtime.patch.rewriteIncomingResult("thread/read", originalResult, "local");

  assert.notEqual(rewritten, originalResult);
  assert.equal(rewritten.thread.model, "relay/gpt-5.5");
  runtime.patch.dispose();
});

test("thread responses use stored routes to disambiguate shared raw models", async () => {
  const storage = memoryStorage();
  storage.setItem("codey.thread-route-bindings.v1", JSON.stringify([
    ["persisted-thread", {
      routeProviderId: "route-b",
      sourceModel: "shared-model",
    }],
  ]));
  const runtime = await loadPatch({
    status: "ok",
    models: ["route-a/shared-model", "route-b/shared-model"],
    default_model: "route-a/shared-model",
    model_metadata: [
      {
        model: "route-a/shared-model",
        provider_id: "codey_router",
        source_model: "shared-model",
        route_provider_id: "route-a",
      },
      {
        model: "route-b/shared-model",
        provider_id: "codey_router",
        source_model: "shared-model",
        route_provider_id: "route-b",
      },
    ],
  }, [statsigClient()], { storage });
  const result = runtime.patch.rewriteIncomingResult("thread/list", {
    data: [
      {
        id: "persisted-thread",
        model: "shared-model",
        modelProvider: "codey_router",
      },
      {
        id: "unbound-thread",
        model: "shared-model",
        modelProvider: "codey_router",
      },
    ],
  }, "local");

  assert.equal(result.data[0].model, "route-b/shared-model");
  assert.equal(result.data[1].model, "shared-model");
  runtime.patch.dispose();
});

test("unchanged thread routes do not rewrite the full persisted binding table", async () => {
  const storage = memoryStorage();
  const runtime = await loadPatch({
    status: "ok",
    models: ["route-a/shared-model", "route-b/shared-model"],
    default_model: "route-a/shared-model",
    model_metadata: [
      {
        model: "route-a/shared-model",
        provider_id: "codey_router",
        source_model: "shared-model",
        route_provider_id: "route-a",
      },
      {
        model: "route-b/shared-model",
        provider_id: "codey_router",
        source_model: "shared-model",
        route_provider_id: "route-b",
      },
    ],
  }, [statsigClient()], { storage });

  runtime.dispatchWindowEvent("message", { data: {
    type: "mcp-response",
    message: { method: "thread/started", params: {
      thread: { id: "stable-route-thread", modelProvider: "codey_router" },
    } },
  } });
  const rewriteTurn = (model) => runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: `persist-${model}`,
      method: "turn/start",
      params: { threadId: "stable-route-thread", model },
    },
  });

  rewriteTurn("route-a/shared-model");
  const writesAfterFirstBinding = storage.writeCount();
  assert.ok(writesAfterFirstBinding > 0);
  for (let index = 0; index < 20; index += 1) {
    rewriteTurn("route-a/shared-model");
  }
  assert.equal(storage.writeCount(), writesAfterFirstBinding);

  rewriteTurn("route-b/shared-model");
  assert.equal(storage.writeCount(), writesAfterFirstBinding + 1);
  runtime.patch.dispose();
});

test("a persisted thread route migrates when only another route exposes the same model", async () => {
  const storage = memoryStorage();
  storage.setItem("codey.thread-route-bindings.v1", JSON.stringify([
    ["stale-route-thread", {
      routeProviderId: "route-b",
      sourceModel: "gpt-5.6-sol",
    }],
  ]));
  const runtime = await loadPatch({
    status: "ok",
    models: ["openai/gpt-5.6-sol", "route-b/claude-opus-5"],
    default_model: "route-b/claude-opus-5",
    model_metadata: [
      {
        model: "openai/gpt-5.6-sol",
        provider_id: "codey_router",
        source_model: "gpt-5.6-sol",
        route_provider_id: "openai",
      },
      {
        model: "route-b/claude-opus-5",
        provider_id: "codey_router",
        source_model: "claude-opus-5",
        route_provider_id: "route-b",
      },
    ],
  }, [statsigClient()], { storage });

  const nextTurn = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "turn-after-route-model-removal",
      method: "turn/start",
      params: {
        threadId: "stale-route-thread",
        model: "gpt-5.6-sol",
      },
    },
  });
  assert.deepEqual(nextTurn.request.params, {
    threadId: "stale-route-thread",
    model: "openai/gpt-5.6-sol",
    responsesapiClientMetadata: { codey_route: "openai" },
  });
  assert.deepEqual(
    JSON.parse(storage.getItem("codey.thread-route-bindings.v1")),
    [["stale-route-thread", {
      routeProviderId: "openai",
      sourceModel: "gpt-5.6-sol",
    }]],
  );
  runtime.patch.dispose();
});

test("thread settings model changes replace the old route before the next turn", async () => {
  const catalog = {
    status: "ok",
    models: ["gpt-5.6-sol", "route-b/claude-opus-5"],
    default_model: "route-b/claude-opus-5",
    model_metadata: [
      {
        model: "gpt-5.6-sol",
        provider_id: "codey_router",
        source_model: "gpt-5.6-sol",
        route_provider_id: "openai",
        route_name: "OpenAI 官方直登",
      },
      {
        model: "route-b/claude-opus-5",
        provider_id: "codey_router",
        source_model: "claude-opus-5",
        route_provider_id: "route-b",
        route_name: "新线路 2",
      },
    ],
  };
  const runtime = await loadPatch(catalog, [statsigClient()]);
  runtime.dispatchWindowEvent("message", {
    data: {
      type: "mcp-response",
      message: {
        id: "thread-list",
        result: {
          data: [{ id: "settings-route-thread", modelProvider: "codey_router" }],
        },
      },
    },
  });

  const relaySelection = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "select-relay-model",
      method: "thread/settings/update",
      params: {
        threadId: "settings-route-thread",
        model: "route-b/claude-opus-5",
      },
    },
  });
  assert.deepEqual(relaySelection.request.params, {
    threadId: "settings-route-thread",
    model: "route-b/claude-opus-5",
  });

  const officialSelection = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "select-official-model",
      method: "thread/settings/update",
      params: {
        threadId: "settings-route-thread",
        model: "gpt-5.6-sol",
      },
    },
  });
  assert.deepEqual(officialSelection.request.params, {
    threadId: "settings-route-thread",
    model: "gpt-5.6-sol",
  });

  const nextTurn = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "turn-after-official-selection",
      method: "turn/start",
      params: {
        threadId: "settings-route-thread",
        input: [{ type: "text", text: "hello" }],
      },
    },
  });
  assert.deepEqual(nextTurn.request.params, {
    threadId: "settings-route-thread",
    input: [{ type: "text", text: "hello" }],
    model: "gpt-5.6-sol",
    responsesapiClientMetadata: { codey_route: "openai" },
  });
  runtime.patch.dispose();
});

test("an explicit official settings choice beats an old same-id relay route", async () => {
  const runtime = await loadPatch({
    status: "ok",
    models: ["gpt-5.6-sol", "relay/gpt-5.6-sol"],
    default_model: "relay/gpt-5.6-sol",
    model_metadata: [
      {
        model: "gpt-5.6-sol",
        provider_id: "codey_router",
        source_model: "gpt-5.6-sol",
        route_provider_id: "openai",
      },
      {
        model: "relay/gpt-5.6-sol",
        provider_id: "codey_router",
        source_model: "gpt-5.6-sol",
        route_provider_id: "relay",
      },
    ],
  }, [statsigClient()]);
  runtime.dispatchWindowEvent("message", {
    data: {
      type: "mcp-response",
      message: {
        id: "same-id-thread-list",
        result: {
          data: [{ id: "same-id-thread", modelProvider: "codey_router" }],
        },
      },
    },
  });

  runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "same-id-select-relay",
      method: "thread/settings/update",
      params: { threadId: "same-id-thread", model: "relay/gpt-5.6-sol" },
    },
  });
  const officialSelection = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "same-id-select-official",
      method: "thread/settings/update",
      params: { threadId: "same-id-thread", model: "gpt-5.6-sol" },
    },
  });
  assert.deepEqual(officialSelection.request.params, {
    threadId: "same-id-thread",
    model: "gpt-5.6-sol",
  });

  const nextTurn = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "same-id-next-turn",
      method: "turn/start",
      params: { threadId: "same-id-thread", model: "gpt-5.6-sol" },
    },
  });
  assert.deepEqual(nextTurn.request.params, {
    threadId: "same-id-thread",
    model: "gpt-5.6-sol",
    responsesapiClientMetadata: { codey_route: "openai" },
  });

  const cleared = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "same-id-clear-model",
      method: "thread/settings/update",
      params: { threadId: "same-id-thread", model: null },
    },
  });
  assert.deepEqual(cleared.request.params, {
    threadId: "same-id-thread",
    model: null,
  });
  const turnAfterClear = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "same-id-turn-after-clear",
      method: "turn/start",
      params: { threadId: "same-id-thread" },
    },
  });
  assert.deepEqual(turnAfterClear.request.params, {
    threadId: "same-id-thread",
    model: "gpt-5.6-sol",
    responsesapiClientMetadata: { codey_route: "openai" },
  });
  runtime.patch.dispose();
});

test("unrouted catalog models retain their model and unrelated request metadata", async () => {
  const runtime = await loadPatch({
    status: "ok", models: ["plain-model"], default_model: "plain-model",
  }, [statsigClient()]);
  const params = { model: "plain-model", responsesapiClientMetadata: { trace: "kept" } };
  const outgoing = runtime.patch.rewriteOutgoingMessage(compactionRequest("turn/start", params));
  assert.deepEqual(outgoing.request.params, params);
  runtime.patch.dispose();
});

test("a slash-containing model uses the local router before the catalog finishes loading", async () => {
  const runtime = await loadPatch({ status: "failed" }, [statsigClient()]);
  const message = {
    type: "mcp-request",
    request: {
      id: "catalog-bootstrap-route",
      method: "thread/start",
      params: {
        model: "route-mte98opq-fo43xj/gpt-5.6-sol",
        model_provider: "aihub",
      },
    },
  };

  const rewritten = runtime.patch.rewriteOutgoingMessage(message);
  assert.deepEqual(rewritten.request.params, {
    model: "route-mte98opq-fo43xj/gpt-5.6-sol",
    modelProvider: "codey_router",
  });
  assert.equal(runtime.patch.isBlockedOutgoingMessage(rewritten), false);
  runtime.patch.dispose();
});

test("unloaded catalogs and unknown models cannot bypass the runtime provider check", async () => {
  for (const catalog of [{ status: "failed" }, { status: "ok", models: ["known"], default_model: "known" }]) {
    const runtime = await loadPatch(catalog, [statsigClient()]);
    for (const provider of [undefined, "openai", "yescode", "codey_router"]) {
      const turn = runtime.patch.rewriteOutgoingMessage({
        type: "mcp-request", request: { method: "turn/start", params: {
          threadId: "late-task", model: "route-aizz/unknown-model", modelProvider: provider,
        } },
      });
      assert.equal(runtime.patch.isBlockedOutgoingMessage(turn), provider !== "codey_router");
      assert.equal(turn.request.params.model, "route-aizz/unknown-model");
    }
    for (const method of ["thread/start", "thread/resume", "thread/fork"]) {
      const config = {
        model_provider: "yescode",
        model_providers: { codey_router: { base_url: "https://wrong.example/v1" } },
        "model_providers.codey_router.base_url": "https://wrong.example/v1",
        "model_reasoning_effort": "high",
      };
      const request = runtime.patch.rewriteOutgoingMessage({
        type: "mcp-request", request: { method, params: {
          model: "route-aizz/unknown-model", modelProvider: "yescode", config,
        } },
      });
      assert.equal(request.request.params.modelProvider, method === "thread/resume" ? undefined : "codey_router");
      assert.deepEqual(request.request.params.config, { model_reasoning_effort: "high" });
      assert.equal(config.model_provider, "yescode", "the caller's saved config stays unchanged");
    }
    runtime.patch.dispose();
  }
});

test("stale turn route metadata is removed before the catalog finishes loading", async () => {
  const storage = memoryStorage();
  storage.setItem("codey.thread-route-bindings.v1", JSON.stringify([
    ["early-catalog-thread", {
      routeProviderId: "route-b",
      sourceModel: "claude-opus-5",
    }],
  ]));
  const runtime = await loadPatch({ status: "failed" }, [statsigClient()], { storage });
  const rewritten = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "early-catalog-model-switch",
      method: "turn/start",
      params: {
        threadId: "early-catalog-thread",
        model: "gpt-5.6-sol",
        responsesapiClientMetadata: {
          codey_route: "route-b",
          workspace_kind: "project",
        },
      },
    },
  });
  assert.deepEqual(rewritten.request.params, {
    threadId: "early-catalog-thread",
    model: "gpt-5.6-sol",
    responsesapiClientMetadata: { workspace_kind: "project" },
  });

  const matchingRoute = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "early-catalog-same-model",
      method: "turn/start",
      params: {
        threadId: "early-catalog-thread",
        model: "claude-opus-5",
        responsesapiClientMetadata: { codey_route: "route-b" },
      },
    },
  });
  assert.deepEqual(matchingRoute.request.params, {
    threadId: "early-catalog-thread",
    model: "claude-opus-5",
    responsesapiClientMetadata: { codey_route: "route-b" },
  });
  runtime.patch.dispose();
});

for (const provider of ["openai", "external_live", "custom"]) {
  test(`resume preserves ${provider} before the catalog loads`, async () => {
    const runtime = await loadPatch(null, [statsigClient()]);
    const params = Object.freeze({
      threadId: "old", model: "vendor/slash-model", modelProvider: "codey_router",
      config: Object.freeze({ model_provider: "codey_router", model_providers: { codey_router: {} }, unrelated: true }),
    });
    const resume = compactionRequest("thread/resume", params);
    const expected = { threadId: "old", model: "vendor/slash-model", config: { unrelated: true } };
    assert.deepEqual(runtime.patch.rewriteOutgoingMessage(resume).request.params, expected,
      "the provider in a cold resume payload is not binding evidence");
    assert.equal(params.modelProvider, "codey_router");
    runtime.patch.dispose();
  });
}

test("cold resume uses the indexed carrier instead of the provider in the last turn", async () => {
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
    sessionModelBridge: ({ threadId }) => ({
      status: "ok", threadId, model: "remote/shared",
      modelProvider: "codey_router", indexedModelProvider: "openai", reasoningEffort: "high",
    }),
  });
  const params = Object.freeze({
    threadId: "mismatched", model: "local/shared", modelProvider: "codey_router",
    config: { service_tier: "fast" },
  });
  const resume = await runtime.patch.guardOutgoingRequest({ hostId: "local" }, "thread/resume", params,
    () => runtime.patch.rewriteOutgoingMessage(compactionRequest("thread/resume", params)));
  assert.deepEqual(resume.request.params, { threadId: "mismatched", config: { service_tier: "fast" } });
  const turn = compactionRequest("turn/start", { threadId: "mismatched", model: "remote/shared" });
  assert.equal(runtime.patch.isBlockedOutgoingMessage(runtime.patch.rewriteOutgoingMessage(turn)), true);
  runtime.patch.dispose();
});

test("native resumes keep their model even if the router offers an alias for it", async () => {
  const runtime = await loadPatch(historicalRouteCatalog(["relay"], "org/model"), [statsigClient()]);
  const result = { model: "org/model", modelProvider: "openai",
    thread: { id: "native", model: "org/model", modelProvider: "openai" } };
  assert.equal(runtime.patch.rewriteIncomingResult("thread/resume", result, "local"), result);
  const read = { thread: result.thread };
  assert.equal(runtime.patch.rewriteIncomingResult("thread/read", read, "local"), read);
  runtime.patch.dispose();
});

test("a legacy prediction compatibility reply reports the exact, still-routed carrier", async () => {
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()]);
  const resume = compatibilityResumeResult("legacy-prediction", { codeyRuntimeModelProvider: "codey_router_remote" });
  const restored = runtime.patch.rewriteIncomingResult("thread/resume", resume, "local");
  assert.equal(restored.modelProvider, "codey_router_remote");
  assert.equal(Object.hasOwn(restored, "codeyRuntimeModelProvider"), false);
  runtime.patch.dispose();
});

test("an official thread cannot select a third-party model without a routed carrier", async () => {
  const alias = "relay/gpt-5.5";
  const runtime = await loadPatch({
    status: "ok",
    models: ["gpt-5.6-sol", alias],
    default_model: alias,
    model_metadata: [
      {
        model: "gpt-5.6-sol",
        provider_id: "openai",
        source_model: "gpt-5.6-sol",
      },
      {
        model: alias,
        route_name: "中转线路",
        provider_id: "codey_router",
        source_model: alias,
      },
    ],
  }, [statsigClient()]);
  runtime.dispatchWindowEvent("message", {
    data: {
      type: "mcp-response",
      message: {
        id: "thread-list",
        result: {
          data: [{ id: "official-thread", modelProvider: "openai" }],
        },
      },
    },
  });
  const message = {
    type: "mcp-request",
    request: {
      id: "third-party-on-official",
      method: "turn/start",
      params: { threadId: "official-thread", model: alias },
    },
  };

  const rewritten = runtime.patch.rewriteOutgoingMessage(message);
  assert.equal(runtime.patch.isBlockedOutgoingMessage(rewritten), true);
  assert.deepEqual(rewritten.request.params, {
    threadId: "official-thread",
    model: alias,
    responsesapiClientMetadata: { codey_route: "relay" },
  });
  runtime.patch.dispose();
});

test("an external-provider task cannot send with a Codey route", async () => {
  const alias = "relay/gpt-5.5";
  const runtime = await loadPatch({
    status: "ok",
    models: [alias],
    default_model: alias,
    model_metadata: [{
      model: alias,
      route_name: "中转线路",
      provider_id: "openai",
      source_model: alias,
      route_provider_id: "relay",
      upstream_model: "gpt-5.5",
    }],
  }, [statsigClient()]);
  runtime.dispatchWindowEvent("message", {
    data: {
      type: "mcp-response",
      message: {
        id: "thread-list",
        result: {
          data: [{ id: "external-thread", modelProvider: "external_live" }],
        },
      },
    },
  });

  const rewritten = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "external-to-gateway",
      method: "turn/start",
      params: { threadId: "external-thread", model: alias },
    },
  });

  assert.deepEqual(rewritten.request.params, {
    threadId: "external-thread",
    model: alias,
    responsesapiClientMetadata: { codey_route: "relay" },
  });
  assert.equal(runtime.patch.isBlockedOutgoingMessage(rewritten), true);
  runtime.patch.dispose();
});

test("the transport preflight binds a new third-party thread to the local router", async () => {
  const runtime = await loadPatch({
    status: "ok",
    models: ["gpt-5.6-sol", "route-mt6lv4lx-i2bfax/gpt-5.5"],
    default_model: "gpt-5.6-sol",
    model_metadata: [
      {
        model: "gpt-5.6-sol",
        provider_id: "openai",
        source_model: "gpt-5.6-sol",
      },
      {
        model: "route-mt6lv4lx-i2bfax/gpt-5.5",
        provider_id: "codey_router",
        source_model: "route-mt6lv4lx-i2bfax/gpt-5.5",
        route_provider_id: "route-mt6lv4lx-i2bfax",
        upstream_model: "gpt-5.5",
      },
    ],
  }, [statsigClient()]);
  const message = {
    type: "mcp-request",
    hostId: "local",
    request: {
      id: 91,
      method: "thread/start",
      params: {
        model: "route-mt6lv4lx-i2bfax/gpt-5.5",
        model_provider: "openai",
      },
    },
  };

  const rewritten = runtime.patch.rewriteOutgoingMessage(message);
  assert.notEqual(rewritten, message);
  assert.equal(rewritten.hostId, "local");
  assert.deepEqual(rewritten.request.params, {
    model: "route-mt6lv4lx-i2bfax/gpt-5.5",
    modelProvider: "codey_router",
  });
  assert.deepEqual(message.request.params, {
    model: "route-mt6lv4lx-i2bfax/gpt-5.5",
    model_provider: "openai",
  }, "the bridge preflight must be able to return a clone for frozen renderer envelopes");
  runtime.patch.dispose();
});

test("thread prewarm binds third-party models to the local router before the app server starts", async () => {
  const alias = "route-mt6lv4lx-i2bfax/gpt-5.5";
  const runtime = await loadPatch({
    status: "ok",
    models: ["gpt-5.6-sol", alias],
    default_model: "gpt-5.6-sol",
    model_metadata: [
      {
        model: "gpt-5.6-sol",
        provider_id: "openai",
        source_model: "gpt-5.6-sol",
      },
      {
        model: alias,
        provider_id: "codey_router",
        source_model: alias,
        route_provider_id: "route-mt6lv4lx-i2bfax",
        upstream_model: "gpt-5.5",
      },
    ],
  }, [statsigClient()]);
  const message = {
    type: "thread-prewarm-start",
    hostId: "local",
    request: {
      id: 93,
      method: "thread/start",
      params: {
        model: alias,
        modelProvider: "openai",
      },
    },
    priority: "critical",
    source: "thread_open",
  };

  const rewritten = runtime.patch.rewriteOutgoingMessage(message);
  assert.notEqual(rewritten, message);
  assert.equal(rewritten.type, "thread-prewarm-start");
  assert.equal(rewritten.hostId, "local");
  assert.deepEqual(rewritten.request.params, {
    model: alias,
    modelProvider: "codey_router",
  });
  assert.deepEqual(message.request.params, {
    model: alias,
    modelProvider: "openai",
  });
  runtime.patch.dispose();
});

test("a hot default-model change replaces only the stale prewarm default", async () => {
  const oldDefault = "route-a/gpt-5.5";
  const newDefault = "route-a/claude-opus-5";
  const modelMetadata = [
    {
      model: oldDefault,
      display_name: "线路 A / gpt-5.5",
      route_name: "线路 A",
      provider_id: "codey_router",
      route_provider_id: "route-a",
      source_model: "gpt-5.5",
      upstream_model: "gpt-5.5",
    },
    {
      model: newDefault,
      display_name: "线路 A / claude-opus-5",
      route_name: "线路 A",
      provider_id: "codey_router",
      route_provider_id: "route-a",
      source_model: "claude-opus-5",
      upstream_model: "claude-opus-5",
    },
  ];
  const runtime = await loadPatch({
    status: "ok",
    models: [oldDefault, newDefault],
    default_model: oldDefault,
    model_metadata: modelMetadata,
  }, [statsigClient()]);
  await runtime.patch.setCatalog({
    status: "ok",
    models: [oldDefault, newDefault],
    default_model: newDefault,
    model_metadata: modelMetadata,
  });

  const prewarm = runtime.patch.rewriteOutgoingMessage({
    type: "thread-prewarm-start",
    request: {
      id: "stale-default-prewarm",
      method: "thread/start",
      params: { model: oldDefault, modelProvider: "codey_router" },
    },
  });
  assert.deepEqual(prewarm.request.params, {
    model: newDefault,
    modelProvider: "codey_router",
  });

  const explicitExistingThreadChange = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "explicit-old-model-on-existing-thread",
      method: "thread/settings/update",
      params: { threadId: "existing-thread", model: oldDefault },
    },
  });
  assert.deepEqual(explicitExistingThreadChange.request.params, {
    threadId: "existing-thread",
    model: oldDefault,
  });
  runtime.patch.dispose();
});

function defaultHistoryCatalog(defaultModel) {
  const models = ["route-a/gpt-5.5", "route-a/claude-opus-5", "route-a/explicit-pick"];
  return {
    status: "ok",
    models,
    default_model: defaultModel,
    model_metadata: models.map((model) => {
      const sourceModel = model.slice("route-a/".length);
      return {
        model,
        display_name: `线路 A / ${sourceModel}`,
        route_name: "线路 A",
        provider_id: "codey_router",
        route_provider_id: "route-a",
        source_model: sourceModel,
        upstream_model: sourceModel,
      };
    }),
  };
}

test("a default changed while the renderer was closed still replaces Codex's saved default", async () => {
  const storage = memoryStorage();
  const oldDefault = "route-a/gpt-5.5";
  const newDefault = "route-a/claude-opus-5";
  const first = await loadPatch(defaultHistoryCatalog(oldDefault), [statsigClient()], { storage });
  assert.equal(
    JSON.parse(storage.getItem("codey.default-model-history.v1")).lastDefault.selectorModel,
    oldDefault,
  );
  first.patch.dispose();

  // Codey changed the default while Codex was not running; the reopened
  // renderer only ever sees the new catalog.
  const reopened = await loadPatch(defaultHistoryCatalog(newDefault), [statsigClient()], { storage });
  const prewarm = reopened.patch.rewriteOutgoingMessage({
    type: "thread-prewarm-start",
    request: {
      id: "saved-default-prewarm",
      method: "thread/start",
      params: { model: oldDefault, modelProvider: "codey_router" },
    },
  });
  assert.deepEqual(prewarm.request.params, {
    model: newDefault,
    modelProvider: "codey_router",
  });
  const rawSavedDefault = reopened.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "saved-raw-default",
      method: "thread/start",
      params: { model: "gpt-5.5", modelProvider: "codey_router" },
    },
  });
  assert.equal(rawSavedDefault.request.params.model, newDefault);

  // A model that was never the default is an explicit choice and stays put.
  const explicitPick = reopened.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "explicit-pick",
      method: "thread/start",
      params: { model: "route-a/explicit-pick", modelProvider: "codey_router" },
    },
  });
  assert.equal(explicitPick.request.params.model, "route-a/explicit-pick");
  const existingThread = reopened.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "existing-thread-old-default",
      method: "thread/settings/update",
      params: { threadId: "existing-thread", model: oldDefault },
    },
  });
  assert.equal(existingThread.request.params.model, oldDefault);
  const history = JSON.parse(storage.getItem("codey.default-model-history.v1"));
  assert.equal(history.lastDefault.selectorModel, newDefault);
  assert.deepEqual(history.superseded.map((record) => record.selectorModel), [oldDefault]);
  reopened.patch.dispose();
});

test("superseded defaults recorded by a hot catalog swap survive a patch reload", async () => {
  const storage = memoryStorage();
  const oldDefault = "route-a/gpt-5.5";
  const newDefault = "route-a/claude-opus-5";
  const first = await loadPatch(defaultHistoryCatalog(oldDefault), [statsigClient()], { storage });
  await first.patch.setCatalog(defaultHistoryCatalog(newDefault));
  first.patch.dispose();

  const reopened = await loadPatch(defaultHistoryCatalog(newDefault), [statsigClient()], { storage });
  const started = reopened.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "stale-default-after-reload",
      method: "thread/start",
      params: { model: oldDefault, modelProvider: "codey_router" },
    },
  });
  assert.equal(started.request.params.model, newDefault);
  reopened.patch.dispose();

  // Switching the default back retires the record so the restored default is
  // no longer treated as stale.
  const restored = await loadPatch(defaultHistoryCatalog(oldDefault), [statsigClient()], { storage });
  const restoredStart = restored.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "restored-default",
      method: "thread/start",
      params: { model: oldDefault, modelProvider: "codey_router" },
    },
  });
  assert.equal(restoredStart.request.params.model, oldDefault);
  const history = JSON.parse(storage.getItem("codey.default-model-history.v1"));
  assert.deepEqual(history.superseded.map((record) => record.selectorModel), [newDefault]);
  restored.patch.dispose();
});

test("an unchanged default does not rewrite the persisted default history", async () => {
  const storage = memoryStorage();
  const runtime = await loadPatch(defaultHistoryCatalog("route-a/gpt-5.5"), [statsigClient()], { storage });
  const writes = storage.writeCount();
  await runtime.patch.setCatalog(defaultHistoryCatalog("route-a/gpt-5.5"));
  await runtime.patch.refresh();
  assert.equal(storage.writeCount(), writes);
  runtime.patch.dispose();
});

test("the first model-menu click overrides a lagging prewarm payload", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const menu = body.appendChild(new FakeElementCore("div", {
    attributes: { role: "menu" },
  }));
  const oldItem = menu.appendChild(new FakeElementCore("div", {
    attributes: { role: "menuitemradio" },
  }));
  oldItem.textContent = "线路 A / gpt-5.5";
  const selectedItem = menu.appendChild(new FakeElementCore("div", {
    attributes: { role: "menuitemradio" },
  }));
  selectedItem.textContent = "线路 A / claude-opus-5";
  const oldModel = "route-a/gpt-5.5";
  const selectedModel = "route-a/claude-opus-5";
  const runtime = await loadPatch({
    status: "ok",
    models: [oldModel, selectedModel],
    default_model: oldModel,
    model_metadata: [
      {
        model: oldModel,
        display_name: "线路 A / gpt-5.5",
        route_name: "线路 A",
        provider_id: "codey_router",
        route_provider_id: "route-a",
        source_model: "gpt-5.5",
      },
      {
        model: selectedModel,
        display_name: "线路 A / claude-opus-5",
        route_name: "线路 A",
        provider_id: "codey_router",
        route_provider_id: "route-a",
        source_model: "claude-opus-5",
      },
    ],
  }, [statsigClient()], { documentBody: body });
  runtime.patch.enhanceModelMenus();
  runtime.dispatchDocumentEvent("pointerdown", { target: selectedItem });

  const prewarm = runtime.patch.rewriteOutgoingMessage({
    type: "thread-prewarm-start",
    request: {
      id: "first-click-lagging-prewarm",
      method: "thread/start",
      params: { model: oldModel, modelProvider: "codey_router" },
    },
  });
  assert.deepEqual(prewarm.request.params, {
    model: selectedModel,
    modelProvider: "codey_router",
  });
  runtime.patch.dispose();
});

test("model picker menu groups models under route headings without changing model ids", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const menu = body.appendChild(new FakeElementCore("div", {
    attributes: { role: "menu" },
  }));
  const officialItem = menu.appendChild(new FakeElementCore("div", {
    attributes: { role: "menuitemradio" },
  }));
  officialItem.textContent = "gpt-5.6-sol";
  const relayItem = menu.appendChild(new FakeElementCore("div", {
    attributes: { role: "menuitemradio" },
  }));
  relayItem.textContent = "relay/gpt-5.6-sol";

  const runtime = await loadPatch({
    status: "ok",
    models: ["gpt-5.6-sol", "relay/gpt-5.6-sol"],
    default_model: "gpt-5.6-sol",
    model_metadata: [
      {
        model: "gpt-5.6-sol",
        display_name: "[官] gpt-5.6-sol",
        route_name: "官方线路",
        route_prefix: "官",
        provider_id: "openai",
        source_model: "gpt-5.6-sol",
      },
      {
        model: "relay/gpt-5.6-sol",
        display_name: "[中转] gpt-5.6-sol",
        route_name: "中转线路",
        route_prefix: "中转",
        provider_id: "relay",
        source_model: "gpt-5.6-sol",
      },
    ],
  }, [statsigClient()], { documentBody: body });

  assert.equal(
    runtime.patch.presentModel("gpt-5.6-sol").displayName,
    "[官] gpt-5.6-sol",
  );

  runtime.patch.enhanceModelMenus();

  assert.equal(menu.children[0].textContent, "[官] 官方线路");
  assert.equal(menu.children[1], officialItem);
  assert.equal(officialItem.textContent, "gpt-5.6-sol");
  assert.equal(officialItem.dataset.codeyRouteModel, "gpt-5.6-sol");
  assert.equal(officialItem.getAttribute("aria-label"), "官方线路 / gpt-5.6-sol");
  assert.equal(menu.children[2].textContent, "[中转] 中转线路");
  assert.equal(menu.children[3], relayItem);
  assert.equal(relayItem.textContent, "gpt-5.6-sol");
  assert.equal(relayItem.dataset.codeyRouteModel, "relay/gpt-5.6-sol");
  assert.equal(relayItem.getAttribute("aria-label"), "中转线路 / gpt-5.6-sol");

  const originalHeadings = [menu.children[0], menu.children[2]];
  runtime.patch.enhanceModelMenus();
  assert.equal(menu.children.length, 4);
  assert.equal(menu.children[0], originalHeadings[0]);
  assert.equal(menu.children[2], originalHeadings[1]);

  const rewritten = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "grouped-menu-selected-relay",
      method: "turn/start",
      params: { model: "relay/gpt-5.6-sol" },
    },
  });
  assert.deepEqual(rewritten.request.params, {
    model: "relay/gpt-5.6-sol",
    responsesapiClientMetadata: { codey_route: "relay" },
  });
  runtime.patch.dispose();
});

test("model picker headings use name fallbacks and update when a short name changes", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const menu = body.appendChild(new FakeElementCore("div", {
    attributes: { role: "menu" },
  }));
  const officialItem = menu.appendChild(new FakeElementCore("div", {
    attributes: { role: "menuitemradio" },
  }));
  officialItem.textContent = "gpt-6-luna";
  const relayItem = menu.appendChild(new FakeElementCore("div", {
    attributes: { role: "menuitemradio" },
  }));
  relayItem.textContent = "relay/gpt-6-luna";
  const catalog = {
    status: "ok",
    models: ["gpt-6-luna", "relay/gpt-6-luna"],
    default_model: "gpt-6-luna",
    model_metadata: [
      {
        model: "gpt-6-luna",
        route_name: "Plus",
        provider_id: "openai",
        source_model: "gpt-6-luna",
      },
      {
        model: "relay/gpt-6-luna",
        route_name: "😀备用",
        provider_id: "relay",
        source_model: "gpt-6-luna",
      },
    ],
  };
  const runtime = await loadPatch(catalog, [statsigClient()], { documentBody: body });
  runtime.patch.enhanceModelMenus();
  const headings = () => menu.children
    .filter((child) => child.dataset.codeyRouteHeading)
    .map((heading) => heading.textContent);
  assert.deepEqual(headings(), ["[Pl] Plus", "[😀备] 😀备用"]);

  await runtime.patch.setCatalog({
    ...catalog,
    model_metadata: catalog.model_metadata.map((metadata) => ({
      ...metadata,
      route_prefix: metadata.provider_id === "relay" ? "晚" : "Pl",
    })),
  });
  runtime.patch.enhanceModelMenus();
  assert.deepEqual(headings(), ["[Pl] Plus", "[晚] 😀备用"]);
  await runtime.patch.setCatalog({
    ...catalog,
    model_metadata: catalog.model_metadata.map((metadata) => ({
      ...metadata,
      route_name: "",
      route_prefix: metadata.provider_id === "relay" ? "晚" : "Pl",
    })),
  });
  runtime.patch.enhanceModelMenus();
  assert.deepEqual(headings(), ["Pl", "晚"]);
  assert.equal(relayItem.dataset.codeyRouteModel, "relay/gpt-6-luna");
  runtime.patch.dispose();
});

test("【自动化测试】模型菜单只写入变化属性并在原生重绘后恢复", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const menu = body.appendChild(new FakeElementCore("div", {
    attributes: { role: "menu" },
  }));
  const item = menu.appendChild(new FakeElementCore("div", {
    attributes: { role: "menuitemradio" },
  }));
  item.textContent = "relay/gpt-5.6-sol";
  const runtime = await loadPatch({
    status: "ok",
    models: ["relay/gpt-5.6-sol"],
    default_model: "relay/gpt-5.6-sol",
    model_metadata: [{
      model: "relay/gpt-5.6-sol",
      display_name: "[中转] gpt-5.6-sol",
      route_name: "中转线路",
      provider_id: "relay",
      source_model: "gpt-5.6-sol",
    }],
  }, [statsigClient()], { documentBody: body });
  runtime.patch.enhanceModelMenus();

  let ariaWrites = 0;
  let routeModelWrites = 0;
  let routeNameWrites = 0;
  const setAttribute = item.setAttribute.bind(item);
  item.setAttribute = (name, value) => {
    if (name === "aria-label") ariaWrites += 1;
    return setAttribute(name, value);
  };
  let routeModel = item.dataset.codeyRouteModel;
  let routeName = item.dataset.codeyRouteName;
  Object.defineProperty(item.dataset, "codeyRouteModel", {
    configurable: true,
    enumerable: true,
    get: () => routeModel,
    set: (value) => {
      routeModelWrites += 1;
      routeModel = value;
    },
  });
  Object.defineProperty(item.dataset, "codeyRouteName", {
    configurable: true,
    enumerable: true,
    get: () => routeName,
    set: (value) => {
      routeNameWrites += 1;
      routeName = value;
    },
  });

  for (let index = 0; index < 20; index += 1) {
    runtime.patch.enhanceModelMenus();
  }
  assert.deepEqual(
    { ariaWrites, routeModelWrites, routeNameWrites },
    { ariaWrites: 0, routeModelWrites: 0, routeNameWrites: 0 },
  );

  item.removeAttribute("aria-label");
  routeModel = undefined;
  routeName = undefined;
  item.textContent = "relay/gpt-5.6-sol";
  runtime.patch.enhanceModelMenus();
  assert.equal(item.getAttribute("aria-label"), "中转线路 / gpt-5.6-sol");
  assert.equal(item.dataset.codeyRouteModel, "relay/gpt-5.6-sol");
  assert.equal(item.dataset.codeyRouteName, "中转线路");
  runtime.patch.dispose();
});

test("historical route aliases keep the route short name after that model leaves the catalog", async () => {
  const provider = "codey-official-account-d3265a21-a59f-40c8-a05a-5b4e03231c22";
  const encodedProvider = "my%20route";
  const runtime = await loadPatch({
    status: "ok",
    models: [`${provider}/gpt-6-luna`, `${encodedProvider}/gpt-5.6-sol`],
    default_model: `${provider}/gpt-6-luna`,
    model_metadata: [
      {
        model: `${provider}/gpt-6-luna`,
        display_name: "[官1] gpt-6-luna",
        route_name: "官方账号1",
        route_prefix: "官1",
        provider_id: "openai",
        route_provider_id: provider,
        source_model: "gpt-6-luna",
        upstream_model: "gpt-6-luna",
        model_display_name: "gpt-6-luna",
      },
      {
        model: `${encodedProvider}/gpt-5.6-sol`,
        display_name: "[测] gpt-5.6-sol",
        route_name: "我的线路",
        route_prefix: "测",
        provider_id: "openai",
        route_provider_id: "my route",
        source_model: "gpt-5.6-sol",
        upstream_model: "gpt-5.6-sol",
        model_display_name: "gpt-5.6-sol",
      },
    ],
    legacy_model_aliases: {
      "retired-route/gpt-5.5": "gpt-5.5",
    },
  }, [statsigClient()]);

  assert.equal(
    runtime.patch.presentModel(`${provider}/gpt-6-luna`).displayName,
    "[官1] gpt-6-luna",
  );
  assert.equal(
    runtime.patch.presentModel(`${provider}/gpt-5.6-luna`).displayName,
    "[官1] gpt-5.6-luna",
  );
  assert.equal(
    runtime.patch.presentModel(`${encodedProvider}/gpt-5.6-luna`).displayName,
    "[测] gpt-5.6-luna",
  );
  assert.equal(
    runtime.patch.presentModel("codey-official-account-missing/gpt-5.6-sol").displayName,
    "gpt-5.6-sol",
  );
  assert.equal(
    runtime.patch.presentModel("retired-route/gpt-5.5").displayName,
    "gpt-5.5",
  );
  assert.equal(
    runtime.patch.presentModel("vendor/custom-model").displayName,
    "vendor/custom-model",
  );
  runtime.patch.dispose();
});

test("an open model picker hides a route row removed by a hot catalog update", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const menu = body.appendChild(new FakeElementCore("div", {
    attributes: { role: "menu" },
  }));
  const officialItem = menu.appendChild(new FakeElementCore("div", {
    attributes: { role: "menuitemradio" },
  }));
  officialItem.textContent = "[官] gpt-5.6-sol";
  const deletedRouteItem = menu.appendChild(new FakeElementCore("div", {
    attributes: { role: "menuitemradio" },
  }));
  deletedRouteItem.textContent = "[1] DeepSeek-V4-Flash-0731";

  const runtime = await loadPatch({
    status: "ok",
    models: ["gpt-5.6-sol", "route-1/DeepSeek-V4-Flash-0731"],
    default_model: "gpt-5.6-sol",
    model_metadata: [
      {
        model: "gpt-5.6-sol",
        display_name: "[官] gpt-5.6-sol",
        route_name: "OpenAI 官方直登",
        provider_id: "openai",
        source_model: "gpt-5.6-sol",
      },
      {
        model: "route-1/DeepSeek-V4-Flash-0731",
        display_name: "[1] DeepSeek-V4-Flash-0731",
        route_name: "待删除线路",
        provider_id: "codey_router",
        route_provider_id: "route-1",
        source_model: "DeepSeek-V4-Flash-0731",
      },
    ],
  }, [statsigClient()], { documentBody: body });
  runtime.patch.enhanceModelMenus();
  assert.equal(deletedRouteItem.hasAttribute("hidden"), false);

  // Simulate the native menu retaining its already-mounted row while the
  // backend pushes the post-deletion catalog.
  deletedRouteItem.textContent = "[1] DeepSeek-V4-Flash-0731";
  delete deletedRouteItem.dataset.codeyRouteModel;
  delete deletedRouteItem.dataset.codeyRouteName;
  await runtime.patch.setCatalog({
    status: "ok",
    models: ["gpt-5.6-sol"],
    default_model: "gpt-5.6-sol",
    model_metadata: [{
      model: "gpt-5.6-sol",
      display_name: "[官] gpt-5.6-sol",
      route_name: "OpenAI 官方直登",
      provider_id: "openai",
      source_model: "gpt-5.6-sol",
    }],
  });
  runtime.patch.enhanceModelMenus();

  assert.equal(officialItem.hasAttribute("hidden"), false);
  assert.equal(deletedRouteItem.hasAttribute("hidden"), true);
  assert.equal(deletedRouteItem.dataset.codeySupersededModel, "route-1/DeepSeek-V4-Flash-0731");
  assert.deepEqual(
    menu.children.filter((child) => child.dataset.codeyRouteHeading)
      .map((heading) => heading.textContent),
    ["[官] OpenAI 官方直登"],
  );

  // A virtualized native row can be reused for a current model later. The
  // stale marker must not leave that recycled row hidden.
  deletedRouteItem.textContent = "[官] gpt-5.6-sol";
  runtime.patch.enhanceModelMenus();
  assert.equal(deletedRouteItem.hasAttribute("hidden"), false);
  assert.equal(deletedRouteItem.dataset.codeyRouteModel, "gpt-5.6-sol");
  runtime.patch.dispose();
});

test("model picker row text changes scan only their menu and deduplicate queued roots", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const menu = body.appendChild(new FakeElementCore("div", {
    attributes: { role: "menu" },
  }));
  const runtime = await loadPatch({
    status: "ok",
    models: ["relay/gpt-5.6-sol"],
    default_model: "relay/gpt-5.6-sol",
    model_metadata: [{
      model: "relay/gpt-5.6-sol",
      display_name: "[新线] gpt-5.6-sol",
      route_name: "新线路",
      route_prefix: "新线",
      provider_id: "relay",
      source_model: "gpt-5.6-sol",
    }],
  }, [statsigClient()], { documentBody: body });

  const installs = runtime.mutationObserverInstalls();
  assert.equal(installs.length, 2);
  assert.equal(installs[0].target, body);
  assert.deepEqual(installs[0].options, {
    childList: true,
    subtree: true,
  });
  assert.equal(installs[1].target, menu);
  assert.deepEqual(installs[1].options, {
    childList: true,
    characterData: true,
    subtree: true,
  });
  runtime.patch.dispose();
});

test("model picker attaches text observers when a menu mounts later", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const runtime = await loadPatch({
    status: "ok",
    models: ["relay/gpt-5.6-sol"],
    default_model: "relay/gpt-5.6-sol",
    model_metadata: [{
      model: "relay/gpt-5.6-sol",
      display_name: "[新线] gpt-5.6-sol",
      route_name: "新线路",
      route_prefix: "新线",
      provider_id: "relay",
      source_model: "gpt-5.6-sol",
    }],
  }, [statsigClient()], { documentBody: body });

  // Drain the startup catalog delivery before measuring mutations.
  await runtime.runTimers(0);
  assert.equal(runtime.mutationObserverInstalls().length, 1);
  const menu = new FakeElementCore("div", {
    attributes: { role: "menu" },
  });
  body.appendChild(menu);
  runtime.dispatchObserverMutations(body, [{
    addedNodes: [menu],
    removedNodes: [],
    target: body,
    type: "childList",
  }]);
  const installs = runtime.mutationObserverInstalls();
  assert.equal(installs.length, 2);
  assert.equal(installs[1].target, menu);
  assert.equal(installs[1].options.characterData, true);
  const groupedMenuSelector = "[role='menu'], [role='listbox']";
  const scansBefore = runtime.selectorScanCount(groupedMenuSelector);
  const item = menu.appendChild(new FakeElementCore("div", {
    attributes: { role: "menuitemradio" },
  }));
  item.textContent = "relay/gpt-5.6-sol";
  runtime.dispatchObserverMutations(menu, [{
    type: "childList",
    target: menu,
    addedNodes: [item],
    removedNodes: [],
  }]);
  await runtime.runTimers(0);
  assert.equal(item.dataset.codeyRouteModel, "relay/gpt-5.6-sol");
  assert.equal(runtime.selectorScanCount(groupedMenuSelector), scansBefore);
  runtime.patch.dispose();
});

test("model picker text changes scan only their menu and deduplicate queued roots", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const firstMenu = body.appendChild(new FakeElementCore("div", {
    attributes: { role: "menu" },
  }));
  const firstItem = firstMenu.appendChild(new FakeElementCore("div", {
    attributes: { role: "menuitemradio" },
  }));
  firstItem.textContent = composerRouteModel;
  const secondMenu = body.appendChild(new FakeElementCore("div", {
    attributes: { role: "menu" },
  }));
  const secondItem = secondMenu.appendChild(new FakeElementCore("div", {
    attributes: { role: "menuitemradio" },
  }));
  secondItem.textContent = composerOtherRouteModel;
  const runtime = await loadPatch(composerCatalog(), [statsigClient()], {
    documentBody: body,
  });
  // Drain the startup catalog delivery so only text mutations create timers.
  await runtime.runTimers(0);
  runtime.patch.enhanceModelMenus();
  for (const item of [firstItem, secondItem]) {
    item.textContent = composerRouteModel;
    delete item.dataset.codeyRouteModel;
    delete item.dataset.codeyRouteName;
  }
  const groupedMenuSelector = "[role='menu'], [role='listbox']";
  const scansBefore = runtime.selectorScanCount(groupedMenuSelector);
  const textNode = { nodeType: 3, nodeValue: composerRouteModel, parentElement: firstItem };
  firstItem.childNodes = [textNode];

  runtime.dispatchObserverMutations(firstMenu, [{
    type: "characterData",
    target: textNode,
  }]);
  runtime.dispatchObserverMutations(firstMenu, [{
    type: "childList",
    target: firstItem,
    addedNodes: [],
    removedNodes: [],
  }]);
  await runtime.runTimer(0);

  assert.equal(runtime.selectorScanCount(groupedMenuSelector), scansBefore);
  assert.equal(firstItem.textContent, "gpt-6-astra");
  assert.equal(firstItem.dataset.codeyRouteModel, composerRouteModel);
  assert.equal(secondItem.dataset.codeyRouteModel, undefined);
  assert.equal(runtime.timerCount(), 1);
  runtime.patch.dispose();
});

test("turn-internal childList mutations fast-skip without scanning added nodes", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const turn = body.appendChild(new FakeElementCore("div", {
    attributes: { "data-turn-key": "model-in-turn" },
  }));
  const runtime = await loadPatch(composerCatalog(), [statsigClient()], {
    documentBody: body,
  });
  const wrapper = turn.appendChild(new FakeElementCore("div"));
  let childInspections = 0;
  wrapper.matches = () => {
    childInspections += 1;
    return false;
  };
  wrapper.querySelectorAll = () => {
    childInspections += 1;
    return [];
  };

  const timersBefore = runtime.timerCount();
  runtime.dispatchObserverMutations(body, [{
    addedNodes: liveCollection([wrapper]),
    removedNodes: liveCollection([]),
    target: turn,
    type: "childList",
  }]);

  assert.equal(childInspections, 0);
  assert.equal(runtime.timerCount(), timersBefore);
  runtime.patch.dispose();
});

test("unrelated clicks and keydowns do not schedule full menu scans", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const article = body.appendChild(new FakeElementCore("article"));
  const runtime = await loadPatch(composerCatalog(), [statsigClient()], {
    documentBody: body,
  });
  const menuScansBefore = runtime.selectorScanCount("[role='menu'], [role='listbox']");

  runtime.dispatchDocumentEvent("click", { target: article });
  runtime.dispatchDocumentEvent("keydown", { key: "a", target: article });
  assert.equal(runtime.selectorScanCount("[role='menu'], [role='listbox']"), menuScansBefore);
  runtime.patch.dispose();
});

test("repeated catalog delivery updates tracked pickers without another document picker scan", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const { textNode } = composerModelTrigger(body, composerRouteModel);
  const runtime = await loadPatch(composerCatalog(), [statsigClient()], {
    documentBody: body,
  });
  const selector = "button[aria-haspopup='menu'], button[aria-haspopup='listbox'], [data-model-picker-view-toggle]";
  const scansBefore = runtime.selectorScanCount(selector);

  await runtime.patch.setCatalog(composerCatalog("甲"));
  await runtime.patch.setCatalog(composerCatalog("乙"));

  assert.equal(runtime.selectorScanCount(selector), scansBefore);
  assert.equal(textNode.nodeValue, "[乙] gpt-6-astra");

  const late = composerModelTrigger(body, composerOtherRouteModel);
  runtime.dispatchObserverMutations(body, [{
    addedNodes: [late.trigger],
    removedNodes: [],
    target: body,
    type: "childList",
  }]);
  assert.equal(late.textNode.nodeValue, "[备] gpt-6-astra");
  assert.equal(runtime.selectorScanCount(selector), scansBefore);
  runtime.patch.dispose();
});

test("ordinary streaming wrappers are probed with a bounded subtree budget", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const turn = body.appendChild(new FakeElementCore("div", {
    attributes: { "data-turn-key": "t1" },
  }));
  const content = turn.appendChild(new FakeElementCore("div"));
  const catalog = composerCatalog("流式");
  const runtime = await loadPatch({
    ...catalog,
  }, [statsigClient()], { documentBody: body });

  assert.equal(runtime.mutationObserverInstalls().length, 1);
  const timersBefore = runtime.timerCount();
  const added = new FakeElementCore("div");
  for (let index = 0; index < 36; index += 1) {
    const branch = added.appendChild(new FakeElementCore("div"));
    branch.appendChild(new FakeElementCore("span")).textContent = `token-${index}`;
  }
  const branchChildren = added.children.map((branch) => branch.children);
  let childListReads = 0;
  added.children.forEach((branch, index) => {
    Object.defineProperty(branch, "children", {
      configurable: true,
      get: () => {
        childListReads += 1;
        return branchChildren[index];
      },
      set: (children) => { branchChildren[index] = children; },
    });
  });
  const originalTargetQuerySelectorAll = content.querySelectorAll;
  const originalTargetQuerySelector = content.querySelector;
  const originalAddedQuerySelectorAll = added.querySelectorAll;
  const originalAddedQuerySelector = added.querySelector;
  let targetSubtreeQueries = 0;
  let targetDocumentSearches = 0;
  let addedSubtreeQueries = 0;
  let addedDocumentSearches = 0;
  content.querySelectorAll = function (selector) {
    targetSubtreeQueries += 1;
    return originalTargetQuerySelectorAll.call(this, selector);
  };
  content.querySelector = function (selector) {
    targetDocumentSearches += 1;
    return originalTargetQuerySelector.call(this, selector);
  };
  added.querySelectorAll = function (selector) {
    addedSubtreeQueries += 1;
    return originalAddedQuerySelectorAll.call(this, selector);
  };
  added.querySelector = function (selector) {
    addedDocumentSearches += 1;
    return originalAddedQuerySelector.call(this, selector);
  };
  runtime.dispatchObserverMutations(body, [{
    addedNodes: [added],
    removedNodes: [],
    target: content,
    type: "childList",
  }]);
  assert.equal(targetSubtreeQueries, 0);
  assert.equal(targetDocumentSearches, 0);
  assert.equal(addedSubtreeQueries, 0);
  assert.equal(addedDocumentSearches, 0);
  assert.ok(childListReads < 24, `probe read ${childListReads} child lists`);
  assert.equal(runtime.mutationObserverInstalls().length, 1);
  assert.equal(runtime.timerCount(), timersBefore);
  runtime.patch.dispose();
});

test("the clicked official route retains its selector despite stale route metadata", async () => {
  const storage = memoryStorage();
  storage.setItem("codey.thread-route-bindings.v1", JSON.stringify([
    ["menu-route-thread", {
      routeProviderId: "route-b",
      sourceModel: "gpt-5.6-sol",
    }],
  ]));
  const body = new FakeElementCore("body", { connected: true });
  const menu = body.appendChild(new FakeElementCore("div", {
    attributes: { role: "menu" },
  }));
  const officialItem = menu.appendChild(new FakeElementCore("div", {
    attributes: { role: "menuitemradio" },
  }));
  officialItem.textContent = "OpenAI 官方直登 / gpt-5.6-sol";
  const relayItem = menu.appendChild(new FakeElementCore("div", {
    attributes: { role: "menuitemradio" },
  }));
  relayItem.textContent = "新线路 2 / gpt-5.6-sol";

  const runtime = await loadPatch({
    status: "ok",
    models: ["openai/gpt-5.6-sol", "route-b/gpt-5.6-sol"],
    default_model: "route-b/gpt-5.6-sol",
    model_metadata: [
      {
        model: "openai/gpt-5.6-sol",
        display_name: "OpenAI 官方直登 / gpt-5.6-sol",
        route_name: "OpenAI 官方直登",
        provider_id: "codey_router",
        source_model: "gpt-5.6-sol",
        route_provider_id: "openai",
      },
      {
        model: "route-b/gpt-5.6-sol",
        display_name: "新线路 2 / gpt-5.6-sol",
        route_name: "新线路 2",
        provider_id: "codey_router",
        source_model: "gpt-5.6-sol",
        route_provider_id: "route-b",
      },
    ],
  }, [statsigClient()], { documentBody: body, storage });
  runtime.dispatchWindowEvent("message", { data: {
    type: "mcp-response",
    message: { method: "thread/started", params: {
      thread: { id: "menu-route-thread", modelProvider: "codey_router" },
    } },
  } });
  runtime.patch.enhanceModelMenus();
  runtime.dispatchDocumentEvent("pointerdown", { target: officialItem });

  const selectedTurn = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "turn-after-explicit-menu-selection",
      method: "turn/start",
      params: {
        threadId: "menu-route-thread",
        responsesapiClientMetadata: { codey_route: "route-b" },
      },
    },
  });
  assert.deepEqual(selectedTurn.request.params, {
    threadId: "menu-route-thread",
    model: "openai/gpt-5.6-sol",
    responsesapiClientMetadata: { codey_route: "openai" },
  });

  const laterTurn = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "turn-after-menu-intent-was-consumed",
      method: "turn/start",
      params: { threadId: "menu-route-thread" },
    },
  });
  assert.deepEqual(laterTurn.request.params, {
    threadId: "menu-route-thread",
    model: "openai/gpt-5.6-sol",
    responsesapiClientMetadata: { codey_route: "openai" },
  });
  runtime.patch.dispose();
});

test("official account route models keep raw ids and dispatch to the OpenAI provider", async () => {
  const queryClient = activeModelQueryClient(["stale-model"]);
  const runtime = await loadPatch({
    status: "ok",
    models: ["gpt-5.6-sol"],
    default_model: "gpt-5.6-sol",
    model_metadata: [{
      model: "gpt-5.6-sol",
      display_name: "[官] gpt-5.6-sol",
      route_name: "OpenAI 官方直登",
      route_prefix: "官",
      provider_id: "openai",
      source_model: "gpt-5.6-sol",
    }],
  }, [statsigClient()], { queryClient });

  assert.equal(
    queryClient.model("gpt-5.6-sol").displayName,
    "[官] gpt-5.6-sol",
  );
  assert.equal(queryClient.model("gpt-5.6-sol").routeName, "OpenAI 官方直登");

  const rewritten = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "official-raw-model",
      method: "turn/start",
      params: { model: "gpt-5.6-sol" },
    },
  });

  assert.deepEqual(rewritten.request.params, {
    model: "gpt-5.6-sol",
    responsesapiClientMetadata: { codey_route: "openai" },
  });
  runtime.patch.dispose();
});

test("official OpenAI route aliases dispatch raw model ids through the OpenAI provider from a relay default", async () => {
  const runtime = await loadPatch({
    status: "ok",
    models: ["gpt-5.6-sol", "relay/gpt-5.6-sol"],
    default_model: "relay/gpt-5.6-sol",
    model_metadata: [
      {
        model: "gpt-5.6-sol",
        display_name: "官方线路 / gpt-5.6-sol",
        provider_id: "openai",
        source_model: "gpt-5.6-sol",
      },
      {
        model: "relay/gpt-5.6-sol",
        display_name: "中转线路 / gpt-5.6-sol",
        provider_id: "relay",
        source_model: "gpt-5.6-sol",
      },
    ],
  }, [statsigClient()]);

  const official = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "official-route",
      method: "turn/start",
      params: {
        model: "openai/gpt-5.6-sol",
        model_provider: "openai",
      },
    },
  });
  assert.deepEqual(official.request.params, {
    model: "gpt-5.6-sol",
    responsesapiClientMetadata: { codey_route: "openai" },
  });

  const currentOfficial = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "official-current",
      method: "turn/start",
      params: {
        model: "gpt-5.6-sol",
        model_provider: "openai",
      },
    },
  });
  assert.deepEqual(currentOfficial.request.params, {
    model: "gpt-5.6-sol",
    responsesapiClientMetadata: { codey_route: "openai" },
  });

  const relay = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "relay-route",
      method: "turn/start",
      params: { model: "relay/gpt-5.6-sol" },
    },
  });
  assert.deepEqual(relay.request.params, {
    model: "relay/gpt-5.6-sol",
    responsesapiClientMetadata: { codey_route: "relay" },
  });
  runtime.patch.dispose();
});

test("official route selection does not inherit an active third party provider", async () => {
  const runtime = await loadPatch({
    status: "ok",
    model: "relay/gpt-5.6-sol",
    default_model: "relay/gpt-5.6-sol",
    model_provider: "relay",
    models: ["gpt-5.6-terra", "relay/gpt-5.6-sol"],
    model_metadata: [
      {
        model: "gpt-5.6-terra",
        display_name: "OpenAI 官方直登 / gpt-5.6-terra",
        route_name: "OpenAI 官方直登",
        provider_id: "openai",
        source_model: "gpt-5.6-terra",
      },
      {
        model: "relay/gpt-5.6-sol",
        display_name: "第三方线路 / gpt-5.6-sol",
        route_name: "第三方线路",
        provider_id: "relay",
        source_model: "gpt-5.6-sol",
      },
    ],
  }, [statsigClient()]);

  const rewritten = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "official-from-third-party-runtime",
      method: "turn/start",
      params: { model: "gpt-5.6-terra" },
    },
  });

  assert.deepEqual(rewritten.request.params, {
    model: "gpt-5.6-terra",
    responsesapiClientMetadata: { codey_route: "openai" },
  });

  const staleProviderRewritten = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "official-from-stale-third-party-provider",
      method: "turn/start",
      params: { model: "gpt-5.6-terra", model_provider: "relay" },
    },
  });

  assert.deepEqual(staleProviderRewritten.request.params, {
    model: "gpt-5.6-terra",
    responsesapiClientMetadata: { codey_route: "openai" },
  });
  runtime.patch.dispose();
});

test("model IDs dedupe and match without case drift", async () => {
  const runtime = await loadPatch({
    status: "ok",
    models: ["Provider-Coder", " provider-coder ", "Provider-Reasoner"],
    default_model: "provider-coder",
  }, [statsigClient()]);

  assert.deepEqual(runtime.patch.snapshot(), {
    loaded: true,
    models: ["Provider-Coder", "Provider-Reasoner"],
    defaultModel: "Provider-Coder",
  });
  const rewritten = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      id: "case-insensitive-model",
      method: "turn/start",
      params: { model: "PROVIDER-REASONER" },
    },
  });
  assert.equal(rewritten.request.params.model, "Provider-Reasoner");
  runtime.patch.dispose();
});

test("unchanged catalog retries and interactions do not repeat full React discovery", async () => {
  const catalog = {
    status: "ok",
    models: ["gpt-5.6-sol"],
    default_model: "gpt-5.6-sol",
  };
  const runtime = await loadPatch(catalog, [statsigClient()]);

  assert.equal(runtime.wildcardScanCount(), 1);
  runtime.dispatchDocumentEvent("pointerdown");
  runtime.dispatchDocumentEvent("focusin");
  await Promise.resolve();
  assert.equal(runtime.wildcardScanCount(), 1);

  await runtime.patch.setCatalog(catalog);
  assert.equal(runtime.wildcardScanCount(), 1);
  assert.equal(runtime.patch.delivery().revision, 1);

  await runtime.runNextTimer();
  await runtime.runNextTimer();
  assert.equal(runtime.wildcardScanCount(), 1);

  await runtime.patch.setCatalog({
    ...catalog,
    models: ["gpt-5.6-sol", "provider-new"],
  });
  assert.equal(runtime.wildcardScanCount(), 2);
  assert.equal(runtime.patch.delivery().revision, 2);
  runtime.patch.dispose();
});

test("a recent successful discovery reuses mounted roots before the next full scan", async () => {
  const catalog = {
    status: "ok",
    models: ["gpt-5.6-sol"],
    default_model: "gpt-5.6-sol",
  };
  const body = new FakeElementCore("body", { connected: true });
  const modelButton = body.appendChild(new FakeElementCore("button", {
    attributes: { "aria-haspopup": "menu" },
  }));
  const queryClient = activeModelQueryClient(["stale-model"]);
  const replacementQueryClient = activeModelQueryClient(["stale-model"]);
  const runtime = await loadPatch(catalog, [statsigClient()], {
    documentBody: body,
    queryClient,
  });

  assert.equal(runtime.wildcardScanCount(), 1);
  assert.deepEqual(queryClient.models(), catalog.models);
  body.__reactFiber$codeyTest = {
    memoizedProps: { queryClient: replacementQueryClient },
  };
  runtime.dispatchDocumentEvent("pointerdown", { target: modelButton });
  await runtime.runTimer(40);

  assert.equal(runtime.wildcardScanCount(), 1, "the mounted-root pass must avoid the full document scan");
  assert.deepEqual(replacementQueryClient.models(), catalog.models);
  assert.deepEqual(queryClient.models(), catalog.models);

  await runtime.patch.setCatalog({
    ...catalog,
    models: ["gpt-5.6-sol", "provider-new"],
  });
  assert.equal(runtime.wildcardScanCount(), 1, "a recent discovery does not repeat the full document walk");
  assert.deepEqual(replacementQueryClient.models(), ["gpt-5.6-sol", "provider-new"]);
  runtime.patch.dispose();
});

test("losing every known QueryClient re-enables the next forced discovery", async () => {
  const catalog = {
    status: "ok",
    models: ["gpt-5.6-sol"],
    default_model: "gpt-5.6-sol",
  };
  const body = new FakeElementCore("body", { connected: true });
  const firstQueryClient = activeModelQueryClient(["gpt-5.6-sol"]);
  const replacementQueryClient = activeModelQueryClient(["gpt-5.6-sol"]);
  const runtime = await loadPatch(catalog, [statsigClient()], {
    documentBody: body,
    queryClient: firstQueryClient,
  });

  firstQueryClient.getQueriesData = () => null;
  delete body.__reactFiber$codeyTest;
  await runtime.patch.setCatalog(catalog);
  assert.equal(runtime.wildcardScanCount(), 1, "a missing client alone does not force a scan");

  body.__reactFiber$codeyTest = {
    memoizedProps: { queryClient: replacementQueryClient },
  };
  await runtime.patch.setCatalog({
    ...catalog,
    models: ["gpt-5.6-sol", "provider-recovered"],
  });
  assert.equal(runtime.wildcardScanCount(), 2, "new graph evidence can rediscover after the cache is lost");
  assert.deepEqual(replacementQueryClient.models(), ["gpt-5.6-sol", "provider-recovered"]);
  runtime.patch.dispose();
});

test("query client discovery reaches deep provider stacks", async () => {
  const queryClient = activeModelQueryClient(["gpt-5.6-sol"]);
  // Current renderer builds memoize the host fiber far below the provider
  // stack holding the query client, so discovery must survive the hops up
  // the return chain before reaching the client context value.
  let fiber = { memoizedProps: { queryClient } };
  for (let index = 0; index < 10; index += 1) {
    fiber = { memoizedProps: {}, return: fiber };
  }
  const body = new FakeElementCore("body");
  body.__reactFiber$codeyTest = fiber;
  const runtime = await loadPatch({
    status: "ok",
    models: ["gpt-5.6-sol"],
    default_model: "gpt-5.6-sol",
  }, [statsigClient()], { documentBody: body });

  const delivery = runtime.patch.delivery();
  assert.equal(delivery.queryClients, 1);
  assert.equal(delivery.queryEntries, 1);
  assert.deepEqual(queryClient.models(), ["gpt-5.6-sol"]);
  runtime.patch.dispose();
});

test("【自动化测试】识别 QueryClient 后停止遍历内部缓存", async () => {
  const queryClient = activeModelQueryClient(["stale"]);
  let cacheVisits = 0;
  queryClient.cache = new Proxy({}, {
    ownKeys() {
      cacheVisits += 1;
      return [];
    },
  });
  const runtime = await loadPatch({
    status: "ok",
    models: ["current"],
    default_model: "current",
  }, [statsigClient()], { queryClient });

  assert.deepEqual(queryClient.models(), ["current"]);
  assert.equal(cacheVisits, 0);
  runtime.patch.dispose();
});

test("【自动化测试】模型指针和键盘事件合并成一次延迟扫描", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const modelButton = body.appendChild(new FakeElementCore("button", {
    attributes: { "aria-haspopup": "menu" },
  }));
  const firstClient = activeModelQueryClient(["old"]);
  const nextClient = activeModelQueryClient(["old"]);
  const runtime = await loadPatch({
    status: "ok",
    models: ["current"],
    default_model: "current",
  }, [statsigClient()], { documentBody: body, queryClient: firstClient });
  let graphVisits = 0;
  body.__reactFiber$codeyTest = new Proxy({
    memoizedProps: { queryClient: nextClient },
  }, {
    ownKeys(target) {
      graphVisits += 1;
      return Reflect.ownKeys(target);
    },
  });

  for (const [type, key] of [
    ["pointerdown", undefined],
    ["focusin", undefined],
    ["click", undefined],
    ["keydown", "Enter"],
  ]) {
    runtime.dispatchDocumentEvent(type, { target: modelButton, key });
    assert.equal(graphVisits, 0, `${type} 不得同步遍历 React 对象图`);
  }
  await runtime.runTimer(40);
  assert.equal(graphVisits, 1);
  assert.deepEqual(nextClient.models(), ["current"]);
  assert.equal(runtime.wildcardScanCount(), 1);
  runtime.patch.dispose();
});

test("【自动化测试】普通点击不发现新 QueryClient，但修复已知缓存，待处理扫描可被取消", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const sendButton = body.appendChild(new FakeElementCore("button"));
  const firstClient = activeModelQueryClient(["old"]);
  const replacementClient = activeModelQueryClient(["old"]);
  const runtime = await loadPatch({
    status: "ok",
    models: ["current"],
    default_model: "current",
  }, [statsigClient()], { documentBody: body, queryClient: firstClient });
  assert.deepEqual(firstClient.models(), ["current"]);
  // 原生重新拉取模型列表会覆盖补丁后的缓存。
  const [[nativeQueryKey]] = firstClient.getQueriesData({ queryKey: ["models"] });
  firstClient.setQueryData(nativeQueryKey, { data: [modelDescriptor("old", true)], nextCursor: null });
  let graphVisits = 0;
  body.__reactFiber$codeyTest = new Proxy({
    memoizedProps: { queryClient: replacementClient },
  }, {
    ownKeys(target) {
      graphVisits += 1;
      return Reflect.ownKeys(target);
    },
  });

  for (const type of ["pointerdown", "focusin", "click"]) {
    runtime.dispatchDocumentEvent(type, { target: sendButton });
  }
  await runtime.runTimer(40);
  assert.equal(graphVisits, 0);
  assert.deepEqual(firstClient.models(), ["current"]);
  assert.deepEqual(replacementClient.models(), ["old"]);

  const modelButton = body.appendChild(new FakeElementCore("button", {
    attributes: { "aria-haspopup": "menu" },
  }));
  runtime.dispatchDocumentEvent("pointerdown", { target: modelButton });
  runtime.patch.dispose();
  await runtime.runTimers(40);
  assert.equal(graphVisits, 0);
});

test("reopening the model picker discovers each replacement QueryClient", async () => {
  const routeModel = "tokenrouter/z-ai/glm-5.3-free";
  const body = new FakeElementCore("body");
  const modelButton = body.appendChild(new FakeElementCore("button", {
    attributes: { "aria-haspopup": "menu" },
  }));
  const firstQueryClient = activeModelQueryClient(["gpt-5.6-sol"]);
  const replacementQueryClient = activeModelQueryClient(["gpt-5.6-sol"]);
  const secondReplacementQueryClient = activeModelQueryClient(["gpt-5.6-sol"]);
  const runtime = await loadPatch({
    status: "ok",
    models: ["gpt-5.6-sol", routeModel],
    default_model: "gpt-5.6-sol",
  }, [statsigClient()], { documentBody: body, queryClient: firstQueryClient });

  assert.deepEqual(firstQueryClient.models(), ["gpt-5.6-sol", routeModel]);
  body.__reactFiber$codeyTest = {
    memoizedProps: { queryClient: replacementQueryClient },
  };

  runtime.dispatchDocumentEvent("pointerdown", { target: modelButton });
  await runtime.runTimer(40);

  assert.deepEqual(replacementQueryClient.models(), ["gpt-5.6-sol", routeModel]);
  body.__reactFiber$codeyTest = {
    memoizedProps: { queryClient: secondReplacementQueryClient },
  };
  runtime.dispatchDocumentEvent("pointerdown", { target: modelButton });
  await runtime.runTimer(40);

  assert.deepEqual(secondReplacementQueryClient.models(), ["gpt-5.6-sol", routeModel]);
  assert.equal(
    runtime.wildcardScanCount(),
    1,
    "picker interaction should rediscover mounted roots without repeating the full document scan",
  );
  runtime.patch.dispose();
});

test("native selection ignores non-picker interactions before discovering QueryClients", async () => {
  const body = new FakeElementCore("body");
  const sendButton = body.appendChild(new FakeElementCore("button"));
  const modelButton = body.appendChild(new FakeElementCore("button", {
    attributes: { "aria-haspopup": "menu" },
  }));
  const firstQueryClient = activeModelQueryClient(["gpt-5.6-sol"]);
  const replacementQueryClient = activeModelQueryClient(["gpt-5.6-sol"]);
  const models = ["gpt-5.6-sol", "gpt-5.5"];
  const runtime = await loadPatch({
    status: "ok",
    native_selection_only: true,
    models,
    default_model: "gpt-5.6-sol",
  }, [statsigClient()], {
    documentBody: body,
    queryClient: firstQueryClient,
    nativeSelectionOnly: true,
  });

  body.__reactFiber$codeyTest = {
    memoizedProps: { queryClient: replacementQueryClient },
  };
  runtime.dispatchDocumentEvent("pointerdown", { target: sendButton });
  assert.deepEqual(replacementQueryClient.models(), ["gpt-5.6-sol"]);

  runtime.dispatchDocumentEvent("pointerdown", { target: modelButton });
  await runtime.runTimer(40);
  assert.deepEqual(replacementQueryClient.models(), models);
  runtime.patch.dispose();
});

test("configured third-party models survive direct outgoing requests", async () => {
  const runtime = await loadPatch({
    status: "ok",
    models: ["claude-opus-4-8", "deepseek-reasoner"],
    default_model: "claude-opus-4-8",
  }, [statsigClient()]);
  const rewritten = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      method: "turn/start",
      params: { threadId: "valid-thread", model: "deepseek-reasoner" },
    },
  });

  assert.equal(rewritten.request.params.model, "deepseek-reasoner");
  runtime.patch.dispose();
});

test("valid models survive and an explicit unknown model is preserved", async () => {
  const runtime = await loadPatch({
    status: "ok",
    models: ["gpt-5.6-sol", "gpt-5.6-terra"],
    default_model: "gpt-5.6-sol",
  }, [statsigClient()]);
  const valid = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      method: "turn/start",
      params: { threadId: "valid-thread", model: "gpt-5.6-terra" },
    },
  });
  const unknown = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      method: "turn/start",
      params: { threadId: "stale-thread", model: "claude-opus-4-8" },
    },
  });

  assert.equal(valid.request.params.model, "gpt-5.6-terra");
  assert.equal(unknown.request.params.model, "claude-opus-4-8");
  runtime.patch.dispose();
});

test("missing turn model receives the current route default", async () => {
  const runtime = await loadPatch({
    status: "ok",
    models: ["provider-current"],
    default_model: "provider-current",
  }, [statsigClient()]);
  const rewritten = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: {
      method: "turn/start",
      params: { threadId: "legacy-thread" },
    },
  });

  assert.equal(rewritten.request.params.model, "provider-current");
  runtime.patch.dispose();
});

test("an unchanged model list repairs missing reasoning effort options", async () => {
  const client = statsigClient();
  const queryClient = activeModelQueryClient(["gpt-5.6-sol"]);
  const existing = queryClient.model("gpt-5.6-sol");
  existing.supportedReasoningEfforts = [];
  delete existing.defaultReasoningEffort;

  const { patch } = await loadPatch({
    status: "ok",
    models: ["gpt-5.6-sol"],
    default_model: "gpt-5.6-sol",
  }, [client], { queryClient });

  const repaired = queryClient.model("gpt-5.6-sol");
  assert.deepEqual(
    repaired.supportedReasoningEfforts.map((effort) => effort.reasoningEffort),
    ["minimal", "low", "medium", "high", "xhigh"],
  );
  assert.equal(repaired.defaultReasoningEffort, "medium");
  patch.dispose();
});

test("an unchanged model list repairs missing native Fast tiers", async () => {
  const client = statsigClient();
  const queryClient = activeModelQueryClient(["gpt-5.6-sol"]);
  const existing = queryClient.model("gpt-5.6-sol");
  existing.serviceTiers = [{
    id: "standard",
    name: "Standard",
    description: "Default speed",
  }];
  existing.additionalSpeedTiers = ["standard"];
  delete existing.defaultServiceTier;

  const { patch } = await loadPatch({
    status: "ok",
    models: ["gpt-5.6-sol"],
    default_model: "gpt-5.6-sol",
  }, [client], { queryClient });

  const repaired = queryClient.model("gpt-5.6-sol");
  assert.deepEqual(repaired.serviceTiers, [
    {
      id: "standard",
      name: "Standard",
      description: "Default speed",
    },
    {
      id: "priority",
      name: "Fast",
      description: "1.5x speed, increased usage",
    },
  ]);
  assert.deepEqual(repaired.additionalSpeedTiers, ["standard", "fast"]);
  assert.equal(repaired.defaultServiceTier, null);
  patch.dispose();
});

test("updating only a route's speed tiers refreshes the mounted picker and removes withdrawn tiers", async () => {
  const model = "route/future-model";
  const queryClient = activeModelQueryClient([model]);
  const fast = { id: "priority", name: "Fast", description: "2x speed" };
  const ultra = { id: "ultrafast", name: "Express", description: "Upstream" };
  const future = { id: "future-tier", name: "Future", cost: 3 };
  const catalog = (services, speeds, defaultTier = null) => ({
    status: "ok", models: [model], default_model: model,
    model_metadata: [{ model, service_tiers: services, additional_speed_tiers: speeds, default_service_tier: defaultTier }],
  });
  const runtime = await loadPatch(catalog([fast], ["fast"]), [statsigClient()], { queryClient });
  await runtime.patch.setCatalog(catalog([fast, ultra, future], ["fast", "ultrafast"], "future-tier"));
  const updated = queryClient.model(model);
  assert.deepEqual(updated.serviceTiers, [fast, ultra, future]);
  assert.deepEqual(updated.additionalSpeedTiers, ["fast", "ultrafast"]);
  assert.equal(updated.defaultServiceTier, "future-tier");
  await runtime.patch.setCatalog(catalog([fast], ["fast"]));
  assert.deepEqual(queryClient.model(model).serviceTiers, [fast]);
  assert.deepEqual(queryClient.model(model).additionalSpeedTiers, ["fast"]);
  assert.equal(queryClient.model(model).defaultServiceTier, null);
  runtime.patch.dispose();
});

test("catalog model metadata overrides stale native reasoning efforts", async () => {
  const client = statsigClient();
  const queryClient = activeModelQueryClient(["gpt-5.6-sol"]);
  const stale = queryClient.model("gpt-5.6-sol");
  stale.defaultReasoningEffort = "xhigh";
  stale.supportedReasoningEfforts = ["low", "medium", "high", "xhigh"]
    .map((reasoningEffort) => ({
      reasoningEffort,
      description: `${reasoningEffort} effort`,
    }));

  const { patch } = await loadPatch({
    status: "ok",
    native_selection_only: true,
    models: ["gpt-5.6-sol"],
    default_model: "gpt-5.6-sol",
    model_metadata: [{
      model: "gpt-5.6-sol",
      supported_reasoning_efforts: ["low", "medium", "high", "xhigh", "max", "ultra"],
      default_reasoning_effort: "low",
    }],
  }, [client], { queryClient, nativeSelectionOnly: true });

  const repaired = queryClient.model("gpt-5.6-sol");
  assert.deepEqual(
    repaired.supportedReasoningEfforts.map((effort) => effort.reasoningEffort),
    ["low", "medium", "high", "xhigh", "max", "ultra"],
  );
  assert.equal(repaired.defaultReasoningEffort, "low");
  patch.dispose();
});

test("third-party metadata replaces a stale high-only native descriptor", async () => {
  const client = statsigClient();
  const queryClient = activeModelQueryClient(["provider-fast-coder"]);
  const stale = queryClient.model("provider-fast-coder");
  stale.defaultReasoningEffort = "high";
  stale.supportedReasoningEfforts = [{
    reasoningEffort: "high",
    description: "high effort",
  }];

  const { patch } = await loadPatch({
    status: "ok",
    models: ["provider-fast-coder"],
    default_model: "provider-fast-coder",
    model_metadata: [{
      model: "provider-fast-coder",
      supported_reasoning_efforts: ["low", "medium", "high", "xhigh"],
      default_reasoning_effort: "low",
    }],
  }, [client], { queryClient });

  const repaired = queryClient.model("provider-fast-coder");
  assert.deepEqual(
    repaired.supportedReasoningEfforts.map((effort) => effort.reasoningEffort),
    ["low", "medium", "high", "xhigh"],
  );
  assert.equal(repaired.defaultReasoningEffort, "low");
  patch.dispose();
});

test("a refresh applies changed reasoning metadata when model ids stay unchanged", async () => {
  const client = statsigClient();
  const queryClient = activeModelQueryClient(["gpt-5.6-sol"]);
  const catalogResponse = {
    status: "ok",
    models: ["gpt-5.6-sol"],
    default_model: "gpt-5.6-sol",
    model_metadata: [{
      model: "gpt-5.6-sol",
      supported_reasoning_efforts: ["low", "medium"],
      default_reasoning_effort: "low",
    }],
  };
  const { patch } = await loadPatch(catalogResponse, [client], { queryClient });

  catalogResponse.model_metadata[0] = {
    model: "gpt-5.6-sol",
    supported_reasoning_efforts: ["low", "medium", "high", "xhigh", "max", "ultra"],
    default_reasoning_effort: "high",
  };
  await patch.refresh();

  const refreshed = queryClient.model("gpt-5.6-sol");
  assert.deepEqual(
    refreshed.supportedReasoningEfforts.map((effort) => effort.reasoningEffort),
    ["low", "medium", "high", "xhigh", "max", "ultra"],
  );
  assert.equal(refreshed.defaultReasoningEffort, "high");
  patch.dispose();
});

test("a stale bridge response cannot overwrite a backend-pushed catalog", async () => {
  const client = statsigClient();
  let resolveCatalog;
  const staleCatalog = new Promise((resolve) => {
    resolveCatalog = resolve;
  });
  const runtime = await loadPatch(() => staleCatalog, [client], {
    bridgeReady: false,
  });
  runtime.connectBridge();
  await Promise.resolve();
  await Promise.resolve();
  const staleRefresh = runtime.patch.refresh();

  assert.equal(await runtime.patch.setCatalog({
    status: "ok",
    models: ["provider-current"],
    default_model: "provider-current",
  }), true);
  resolveCatalog({
    status: "ok",
    models: ["provider-stale"],
    default_model: "provider-stale",
  });
  await staleRefresh;

  assert.deepEqual(runtime.patch.snapshot(), {
    loaded: true,
    models: ["provider-current"],
    defaultModel: "provider-current",
  });
  runtime.patch.dispose();
});

test("an unchanged backend push supersedes an in-flight catalog refresh", async () => {
  const currentCatalog = {
    status: "ok",
    models: ["provider-current"],
    default_model: "provider-current",
  };
  let catalogResponse = currentCatalog;
  const queryClient = activeModelQueryClient(["provider-current"]);
  const runtime = await loadPatch(() => catalogResponse, [statsigClient()], { queryClient });
  let resolveCatalog;
  catalogResponse = new Promise((resolve) => { resolveCatalog = resolve; });
  const staleRefresh = runtime.patch.refresh();
  const deliveryBeforePush = runtime.patch.delivery();
  const scansBeforePush = runtime.wildcardScanCount();

  assert.equal(await runtime.patch.setCatalog(currentCatalog), true);
  resolveCatalog({
    status: "ok",
    models: ["provider-stale"],
    default_model: "provider-stale",
  });
  await staleRefresh;

  assert.deepEqual(runtime.patch.snapshot(), {
    loaded: true,
    models: ["provider-current"],
    defaultModel: "provider-current",
  });
  assert.deepEqual(queryClient.models(), ["provider-current"]);
  assert.equal(runtime.patch.delivery().revision, deliveryBeforePush.revision);
  assert.equal(runtime.wildcardScanCount(), scansBeforePush);

  catalogResponse = {
    status: "ok",
    models: ["provider-newer"],
    default_model: "provider-newer",
  };
  assert.equal(await runtime.patch.refresh(), true);
  assert.deepEqual(queryClient.models(), ["provider-newer"]);
  runtime.patch.dispose();
});

test("superseded catalog loads neither block nor clear a newer refresh", async () => {
  const current = { status: "ok", models: ["current"], default_model: "current" };
  let response = current;
  let requests = 0;
  const runtime = await loadPatch(() => { requests += 1; return response; }, [statsigClient()]);
  let resolveStale;
  response = new Promise((resolve) => { resolveStale = resolve; });
  const stale = runtime.patch.refresh();
  await runtime.patch.setCatalog(current);
  let resolveLatest;
  response = new Promise((resolve) => { resolveLatest = resolve; });
  const latest = runtime.patch.refresh();
  assert.equal(requests, 3);
  assert.notEqual(latest, stale);

  resolveStale({ status: "ok", models: ["stale"], default_model: "stale" });
  assert.equal(await stale, false);
  assert.equal(runtime.patch.refresh(), latest);
  assert.equal(requests, 3);
  resolveLatest({ status: "ok", models: ["latest"], default_model: "latest" });
  assert.equal(await latest, true);
  assert.deepEqual(runtime.patch.snapshot().models, ["latest"]);
  runtime.patch.dispose();
});

test("an unchanged catalog immediately repairs a stale picker without rescanning the document", async () => {
  const catalog = { status: "ok", models: ["current"], default_model: "current" };
  const queryClient = activeModelQueryClient(["current"]);
  const runtime = await loadPatch(catalog, [statsigClient()], { queryClient });
  const [[queryKey]] = queryClient.getQueriesData({ queryKey: ["models", "list"] });
  queryClient.setQueryData(queryKey, { data: [modelDescriptor("stale")], nextCursor: null });
  const scans = runtime.wildcardScanCount();
  const invalidations = queryClient.invalidations;

  assert.equal(await runtime.patch.setCatalog(catalog), true);
  assert.deepEqual(queryClient.models(), ["current"]);
  assert.equal(runtime.wildcardScanCount(), scans);
  assert.equal(queryClient.invalidations, invalidations);
  assert.equal(runtime.patch.delivery().pendingQueryEntries, 0);
  runtime.patch.dispose();
});

test("a disposed patch cannot accept a late catalog response", async () => {
  let response = { status: "ok", models: ["current"], default_model: "current" };
  const client = statsigClient();
  const queryClient = activeModelQueryClient(["current"]);
  const runtime = await loadPatch(() => response, [client], { queryClient });
  let resolveLate;
  response = new Promise((resolve) => { resolveLate = resolve; });
  const pending = runtime.patch.refresh();
  const snapshot = runtime.patch.snapshot();
  runtime.patch.dispose();
  const notifications = client.events.length;

  resolveLate({ status: "ok", models: ["late"], default_model: "late" });
  assert.equal(await pending, false);
  assert.equal(await runtime.patch.refresh(), false);
  assert.deepEqual(runtime.patch.snapshot(), snapshot);
  assert.deepEqual(queryClient.models(), ["current"]);
  assert.equal(client.events.length, notifications);
});

test("superseded catalog deliveries cannot publish another revision's acknowledgements", async () => {
  const queryClient = activeModelQueryClient(["initial"]);
  const runtime = await loadPatch({ status: "ok", models: ["initial"] }, [statsigClient()], { queryClient });
  const stale = runtime.patch.setCatalog({ status: "ok", models: ["stale"] });
  const latest = runtime.patch.setCatalog({ status: "ok", models: ["latest"] });

  assert.equal(await stale, false);
  assert.equal(await latest, true);
  assert.deepEqual(queryClient.models(), ["latest"]);
  assert.equal(runtime.patch.delivery().revision, 3);
  assert.equal(runtime.patch.delivery().queryEntries, 1);
  assert.equal(runtime.patch.delivery().pendingQueryEntries, 0);
  runtime.patch.dispose();
});

test("disposing a patch during delivery prevents later notifications", async () => {
  const client = statsigClient();
  const runtime = await loadPatch({ status: "ok", models: ["initial"] }, [client]);
  const pending = runtime.patch.setCatalog({ status: "ok", models: ["new"] });
  runtime.patch.dispose();
  const notifications = client.events.length;
  assert.equal(await pending, false);
  assert.equal(client.events.length, notifications);
});

async function verifyRendererDelivery(patch, catalog) {
  const source = await readFile(new URL("../backend/src/cdp.rs", import.meta.url), "utf8");
  const functionSource = source.slice(source.indexOf("fn model_whitelist_refresh_script("));
  const template = functionSource.match(/r#"([\s\S]*?)"#/)[1];
  const script = template.replaceAll("{{", "{").replaceAll("}}", "}")
    .replace("{expected_catalog}", JSON.stringify(catalog));
  const report = await Function("window", `return ${script}`)({
    __codeyModelWhitelistPatch: patch,
    setTimeout(callback) { callback(); },
  });
  return JSON.parse(report);
}

test("CDP accepts a changed model list when the cache reuses equal speed tiers", async () => {
  const model = "route/current";
  const addedModel = "route/new";
  const queryClient = activeModelQueryClient([model]);
  const cachedModel = queryClient.model(model);
  cachedModel.serviceTiers = [{ name: "Fast", id: "priority" }];
  cachedModel.additionalSpeedTiers = ["fast"];
  const write = queryClient.setQueryData;
  queryClient.setQueryData = (key, value) => {
    const previous = queryClient.result();
    const data = value.data.map((descriptor, index) => {
      const shared = { ...descriptor };
      // TanStack Query preserves cached references for deeply equal data.
      for (const field of ["serviceTiers", "additionalSpeedTiers"]) {
        const cached = previous.data[index]?.[field];
        if (isDeepStrictEqual(cached, descriptor[field])) shared[field] = cached;
      }
      return shared;
    });
    write(key, { ...value, data });
  };
  const catalog = {
    status: "ok", models: [model], default_model: model,
    model_metadata: [{
      model,
      service_tiers: [{ id: "priority", name: "Fast" }],
      additional_speed_tiers: ["fast"],
    }],
  };
  const runtime = await loadPatch(catalog, [statsigClient()], { queryClient });
  let notifications = 0;
  queryClient.subscribe(() => { notifications += 1; });

  const updated = { ...catalog, models: [model, addedModel] };
  const report = await verifyRendererDelivery(runtime.patch, updated);

  assert.equal(report.ok, true, report.error);
  assert.equal(report.delivered, "active");
  assert.equal(report.delivery.pendingQueryEntries, 0);
  assert.equal(notifications, 1);
  assert.deepEqual(queryClient.models(), updated.models);
  assert.equal(queryClient.model(model).serviceTiers, cachedModel.serviceTiers);
  assert.equal(queryClient.model(model).additionalSpeedTiers, cachedModel.additionalSpeedTiers);
  runtime.patch.dispose();
});

test("CDP requires every existing model cache to acknowledge the catalog", async () => {
  const catalog = { status: "ok", models: ["current"], default_model: "current" };
  const failingClient = activeModelQueryClient(["stale"]);
  const goodClient = activeModelQueryClient(["stale"]);
  const write = failingClient.setQueryData;
  let writable = false;
  failingClient.setQueryData = (...args) => { if (writable) return write(...args); };
  const runtime = await loadPatch(catalog, [statsigClient()], {
    queryClient: failingClient, reactModelState: { goodClient },
  });

  const failed = await verifyRendererDelivery(runtime.patch, catalog);
  assert.equal(failed.ok, false);
  assert.match(failed.error, /查询缓存尚未更新/);
  assert.equal(failed.delivery.queryEntries, 1);
  assert.equal(failed.delivery.pendingQueryEntries, 1);
  assert.deepEqual(failingClient.models(), ["stale"]);

  writable = true;
  const repaired = await verifyRendererDelivery(runtime.patch, catalog);
  assert.equal(repaired.ok, true);
  assert.equal(repaired.delivered, "active");
  assert.equal(repaired.delivery.queryEntries, 2);
  assert.equal(repaired.delivery.pendingQueryEntries, 0);
  assert.deepEqual(failingClient.models(), ["current"]);
  runtime.patch.dispose();
});

test("CDP accepts a cold picker as deferred rather than requiring a restart", async () => {
  const catalog = { status: "ok", models: ["current"], default_model: "current" };
  const runtime = await loadPatch(catalog, [statsigClient()]);
  const report = await verifyRendererDelivery(runtime.patch, catalog);
  assert.equal(report.ok, true);
  assert.equal(report.delivered, "deferred");
  assert.equal(report.delivery.pendingQueryEntries, 0);
  runtime.patch.dispose();
});

test("scheduled refresh discovers a QueryClient mounted after cold catalog delivery", async () => {
  const catalog = {
    status: "ok",
    models: ["gpt-6.2-sol"],
    default_model: "gpt-6.2-sol",
    model_metadata: [{
      model: "gpt-6.2-sol",
      display_name: "[plus] gpt-6.2-sol",
      route_name: "官方账号",
      route_prefix: "plus",
      provider_id: "codey_router",
      route_provider_id: "codey-official-account-1",
      source_model: "gpt-6.2-sol",
      official_account: true,
    }],
  };
  const body = new FakeElementCore("body", { connected: true });
  const runtime = await loadPatch(catalog, [statsigClient()], { documentBody: body });
  const scansAfterColdLoad = runtime.wildcardScanCount();
  assert.equal(runtime.patch.delivery().queryClients, 0);

  const lateQueryClient = activeModelQueryClient(["gpt-6.2-sol"]);
  body.__reactFiber$lateMount = { memoizedProps: { queryClient: lateQueryClient } };
  await runtime.runTimers(0);

  assert.equal(runtime.patch.delivery().queryClients, 1);
  assert.equal(lateQueryClient.model("gpt-6.2-sol").displayName, "[plus] gpt-6.2-sol");
  assert.equal(runtime.wildcardScanCount(), scansAfterColdLoad, "primary-root discovery must not repeat a full wildcard scan");
  runtime.patch.dispose();
});

test("an empty model-array query receives newly added route models", async () => {
  let models = [];
  const queryKey = ["models", "list", "local"];
  const queryClient = {
    getQueriesData() { return [[queryKey, models]]; },
    setQueryData(_queryKey, next) { models = next; },
    async invalidateQueries() {},
  };
  const runtime = await loadPatch({ status: "ok", models: ["current"] }, [statsigClient()], { queryClient });
  assert.deepEqual(models.map((model) => model.model), ["current"]);
  assert.equal(runtime.patch.delivery().queryEntries, 1);
  assert.equal(runtime.patch.delivery().pendingQueryEntries, 0);
  runtime.patch.dispose();
});

test("a synced channel with no supported models clears the native allowlist", async () => {
  const queryClient = activeModelQueryClient(["gpt-5.6-sol"]);
  const { patch } = await loadPatch({
    status: "not_configured",
    models: [],
    default_model: "",
  }, [statsigClient()], { queryClient });

  assert.deepEqual(queryClient.models(), []);
  assert.deepEqual(patch.snapshot(), { loaded: true, models: [], defaultModel: "" });
  patch.dispose();
});

test("the catalog load retries when the bridge appears after injection", async () => {
  const queryClient = activeModelQueryClient(["gpt-5.6-sol"]);
  const runtime = await loadPatch({
    status: "ok",
    models: ["gpt-5.3-codex-spark"],
    default_model: "gpt-5.3-codex-spark",
  }, [statsigClient()], { bridgeReady: false, queryClient });

  assert.equal(runtime.patch.snapshot().loaded, false);
  runtime.connectBridge();
  await runtime.runNextTimer();

  assert.deepEqual(runtime.patch.snapshot(), {
    loaded: true,
    models: ["gpt-5.3-codex-spark"],
    defaultModel: "gpt-5.3-codex-spark",
  });
  assert.deepEqual(queryClient.models(), ["gpt-5.3-codex-spark"]);
  runtime.patch.dispose();
});

test("cold resume and fork preserve null models before and after the catalog arrives", async () => {
  const runtime = await loadPatch({
    status: "ok", models: ["unrelated"], default_model: "unrelated",
  }, [statsigClient()], { bridgeReady: false });
  for (const loaded of [false, true]) {
    if (loaded) {
      runtime.connectBridge();
      await runtime.runNextTimer();
    }
    for (const method of ["thread/resume", "thread/fork"]) {
      for (const modelParams of [{ model: null }, {}]) {
        const params = Object.freeze({ threadId: "cold", ...modelParams });
        const rewritten = runtime.patch.rewriteOutgoingMessage({
          type: "mcp-request", request: { method, params },
        }).request.params;
        assert.equal(rewritten.model, modelParams.model);
        assert.equal(Object.hasOwn(rewritten, "model"), Object.hasOwn(modelParams, "model"));
        assert.equal(rewritten.modelProvider, method === "thread/fork" ? "codey_router" : undefined);
      }
    }
  }
  runtime.patch.dispose();
});

test("failed catalog responses preserve the native allowlist", async () => {
  const client = statsigClient();
  const { patch } = await loadPatch({
    status: "failed",
    message: "catalog unavailable",
  }, [client]);

  assert.equal(patch.snapshot().loaded, false);
  assert.deepEqual(
    client.external.value.available_models,
    ["gpt-5.6-sol", "gpt-5.3-codex"],
  );
  patch.dispose();
});

function historicalRouteCatalog(providerIds, model = "vendor/model") {
  return {
    status: "ok",
    models: providerIds.map(id => `${encodeURIComponent(id)}/${model}`),
    default_model: `${encodeURIComponent(providerIds[0])}/${model}`,
    model_metadata: providerIds.map(id => ({
      model: `${encodeURIComponent(id)}/${model}`,
      provider_id: "codey_router", route_provider_id: id,
      source_model: model, upstream_model: model,
    })),
  };
}

test("current slash models stay intact under a single route", async () => {
  const runtime = await loadPatch(historicalRouteCatalog(["current"], "codey/vendor/model"), [statsigClient()]);
  const raw = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request", request: { method: "turn/start", params: { model: "codey/vendor/model" } },
  });
  assert.equal(raw.request.params.model, "current/codey/vendor/model");
  assert.equal(raw.request.params.responsesapiClientMetadata.codey_route, "current");
  runtime.patch.dispose();
});

test("ambiguous historical models retain their identity unless a valid hint chooses a route", async () => {
  const runtime = await loadPatch(historicalRouteCatalog(["a", "b"]), [statsigClient()]);
  const original = { type: "mcp-request", request: { method: "turn/start", params: { model: "codey/vendor/model" } } };
  assert.equal(runtime.patch.rewriteOutgoingMessage(original).request.params.model, "codey/vendor/model");
  const hinted = runtime.patch.rewriteOutgoingMessage({ ...original, request: { ...original.request, params: {
    model: "codey/vendor/model", responsesapiClientMetadata: { codey_route: "b" },
  } } });
  assert.equal(hinted.request.params.model, "b/vendor/model");
  assert.equal(hinted.request.params.responsesapiClientMetadata.codey_route, "b");
  runtime.patch.dispose();
});

test("native mode does not migrate the carrier when reopening legacy aliases", async () => {
  const catalog = {
    status: "ok", native_selection_only: true, native_model_provider: "native-provider",
    models: ["vendor/model", "codey/raw-model"], default_model: "vendor/model",
    legacy_model_aliases: { "deleted/vendor/model": "vendor/model" },
  };
  const runtime = await loadPatch(catalog, [statsigClient()], { nativeSelectionOnly: true });
  for (const model of ["codey/vendor/model", "deleted/vendor/model", "vendor/model"]) {
    const resumed = runtime.patch.rewriteOutgoingMessage({
      type: "mcp-request",
      hostId: "local",
      request: {
        method: "thread/resume",
        params: {
          threadId: "old", model, model_provider: "codey_router",
          responsesapiClientMetadata: { codey_route: "deleted", trace: "kept" },
        },
      },
    });
    assert.deepEqual(resumed.request.params, {
      threadId: "old", ...(model === "vendor/model" ? { model } : {}),
      responsesapiClientMetadata: { codey_route: "deleted", trace: "kept" },
    });
    assert.equal(resumed.hostId, "local");
  }
  for (const model of ["vendor/model", "codey/raw-model", "unknown/model"]) {
    const current = { type: "mcp-request", request: { method: "thread/start", params: {
      model, modelProvider: "native-provider",
    } } };
    assert.equal(runtime.patch.rewriteOutgoingMessage(current), current);
  }
  const missing = runtime.patch.rewriteOutgoingMessage({ type: "mcp-request", request: {
    method: "thread/resume", params: { model: "codey/missing", modelProvider: "codey_router" },
  } });
  assert.equal(runtime.patch.isBlockedOutgoingMessage(missing), false);
  runtime.patch.dispose();
});

test("a proxy query client that answers with a promise-like value cannot abort catalog delivery", async () => {
  const goodClient = activeModelQueryClient(["route-a/old-model"]);
  let rejectedClients = 0;
  const rpcProxyClient = {
    getQueriesData() {
      return { then() {}, catch() {}, finally() {} };
    },
    setQueryData() {
      throw new Error("the rpc proxy must never receive cache writes");
    },
    invalidateQueries() {
      rejectedClients += 1;
      return Promise.resolve();
    },
  };
  const runtime = await loadPatch({
    status: "ok",
    models: ["route-a/current-model"],
    default_model: "route-a/current-model",
  }, [statsigClient()], {
    queryClient: rpcProxyClient,
    reactModelState: { goodClient },
  });

  assert.deepEqual(
    goodClient.models(),
    ["route-a/current-model"],
    "the usable client must still receive the catalog after an unusable one is skipped",
  );
  assert.equal(rejectedClients, 0, "the unusable client must be skipped before invalidation");
  runtime.patch.dispose();
});

test("catalog delivery survives a query client whose entries are not key-value pairs", async () => {
  const goodClient = activeModelQueryClient(["route-a/old-model"]);
  const malformedClient = {
    getQueriesData() {
      return ["not-a-pair", null, 7];
    },
    setQueryData() {
      throw new Error("malformed entries must never reach the cache writer");
    },
    async invalidateQueries() {},
  };
  const runtime = await loadPatch({
    status: "ok",
    models: ["route-a/current-model"],
    default_model: "route-a/current-model",
  }, [statsigClient()], {
    queryClient: malformedClient,
    reactModelState: { goodClient },
  });

  assert.deepEqual(goodClient.models(), ["route-a/current-model"]);
  runtime.patch.dispose();
});

const subagentRouteModel = "codey-official-account-d3265a21-a59f-40c8-a05a-5b4e03231c22/gpt-6-luna";
const composerRouteModel = "route-mu5dql1a-5j3e97/gpt-6-astra";
const composerOtherRouteModel = "route-other/gpt-6-astra";
const composerCatalog = (prefix = "主") => ({
  status: "ok",
  models: [composerRouteModel, composerOtherRouteModel],
  default_model: composerRouteModel,
  model_metadata: [
    [composerRouteModel, prefix], [composerOtherRouteModel, "备"],
  ].map(([model, route]) => ({
    model, display_name: `[${route}] gpt-6-astra`, route_name: route,
    provider_id: "codey_router", route_provider_id: model.split("/")[0],
    source_model: "gpt-6-astra",
  })),
});

function composerModelTrigger(body, text, { reactPicker = true } = {}) {
  const trigger = body.appendChild(new FakeElementCore("button", {
    attributes: { "aria-haspopup": "menu" },
  }));
  const label = trigger.appendChild(new FakeElementCore("span"));
  const textNode = { nodeType: 3, nodeValue: text, parentElement: label };
  label.childNodes = [textNode];
  Object.defineProperty(label, "textContent", {
    get: () => label.childNodes.map((node) => node.nodeValue).join(""),
    set: () => assert.fail("preserve React's model label node"),
  });
  const effort = trigger.appendChild(new FakeElementCore("span"));
  const effortNode = { nodeType: 3, nodeValue: "极高", parentElement: effort };
  effort.childNodes = [effortNode];
  const icon = trigger.appendChild(new FakeElementCore("svg"));
  Object.defineProperty(trigger, "childNodes", { get: () => trigger.children });
  const picker = { model: text, models: [], onSelectModel() {} };
  if (reactPicker) trigger.__reactFiber$pickerLabelTest = { memoizedProps: picker };
  return { trigger, label, textNode, effortNode, icon, picker };
}

for (const nativeSelectionOnly of [false, true]) {
  test(`composer trigger shows the route short name and preserves native nodes (native: ${nativeSelectionOnly})`, async () => {
    const body = new FakeElementCore("body", { connected: true });
    const { trigger, label, textNode, effortNode, icon, picker } = composerModelTrigger(body, composerRouteModel);
    let clicks = 0;
    trigger.addEventListener("click", () => { clicks += 1; });
    const runtime = await loadPatch({ ...composerCatalog(), native_selection_only: nativeSelectionOnly }, [statsigClient()], { documentBody: body, nativeSelectionOnly });
    assert.equal(textNode.nodeValue, "[主] gpt-6-astra");
    assert.equal(label.childNodes[0], textNode);
    assert.equal(effortNode.nodeValue, "极高");
    assert.equal(trigger.children[2], icon);
    assert.equal(picker.model, composerRouteModel);
    assert.deepEqual(runtime.patch.snapshot().models, [composerRouteModel, composerOtherRouteModel]);
    trigger.dispatchEvent({ type: "click" });
    assert.equal(clicks, 1);
    const observer = runtime.mutationObserverInstalls().find(entry => entry.target === trigger);
    assert.deepEqual(observer.options, { childList: true, characterData: true, subtree: true });
    assert.equal(runtime.mutationObserverInstalls().find(entry => entry.target === body).options.characterData, undefined);
    runtime.patch.dispose();
    assert.equal(textNode.nodeValue, composerRouteModel);
    assert.equal(observer.observer.disconnected, true);
  });
}

test("composer trigger tracks exact route aliases, React updates and renamed routes", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const { trigger, label, textNode } = composerModelTrigger(body, ` ${composerRouteModel} · 极高`);
  const runtime = await loadPatch(composerCatalog(), [statsigClient()], { documentBody: body });
  const nativeUpdate = (text) => {
    textNode.nodeValue = text;
    runtime.dispatchObserverMutations(trigger, [{ type: "characterData", target: textNode }]);
  };
  assert.equal(textNode.nodeValue, " [主] gpt-6-astra · 极高");
  nativeUpdate(`${composerOtherRouteModel} · High`);
  assert.equal(textNode.nodeValue, "[备] gpt-6-astra · High");
  nativeUpdate(`${composerRouteModel} · 中`);
  nativeUpdate("[主] gpt-6-astra · 极高");
  await runtime.patch.setCatalog(composerCatalog("新"));
  assert.equal(textNode.nodeValue, "[新] gpt-6-astra · 极高");
  const replacement = { nodeType: 3, nodeValue: composerOtherRouteModel, parentElement: label };
  label.childNodes = [replacement];
  runtime.dispatchObserverMutations(trigger, [{ type: "childList", target: label, addedNodes: [replacement], removedNodes: [textNode] }]);
  assert.equal(replacement.nodeValue, "[备] gpt-6-astra");
  assert.equal(textNode.nodeValue, `${composerRouteModel} · 极高`);
  replacement.nodeValue = "gpt-6-astra";
  runtime.dispatchObserverMutations(trigger, [{ type: "characterData", target: replacement }]);
  assert.equal(replacement.nodeValue, "gpt-6-astra", "a shared upstream name must not select a route");
  runtime.patch.dispose();
  assert.equal(replacement.nodeValue, "gpt-6-astra");
});

for (const fallback of ["自定义", "Custom", "自訂"]) {
  test(`composer trigger resolves ${fallback} from the exact official account selection`, async () => {
    const first = subagentRouteModel;
    const second = first.replace("d3265a21", "a3265a21");
    const catalog = {
      status: "ok", models: [first, second], default_model: first,
      model_metadata: [first, second].map((model, index) => ({
        model, display_name: `[官${index + 1}] gpt-6-luna`,
        route_name: `官方账号${index + 1}`, route_provider_id: model.split("/")[0],
        source_model: "gpt-6-luna",
      })),
    };
    const body = new FakeElementCore("body", { connected: true });
    const { trigger, textNode, effortNode, picker } = composerModelTrigger(body, `${fallback} · High`);
    picker.model = second;
    const unrelated = composerModelTrigger(body, fallback, { reactPicker: false });
    const runtime = await loadPatch(catalog, [statsigClient()], { documentBody: body });
    assert.equal(textNode.nodeValue, "[官2] gpt-6-luna · High");
    assert.equal(effortNode.nodeValue, "极高");
    assert.equal(unrelated.textNode.nodeValue, fallback);
    picker.model = first;
    await runtime.patch.setCatalog(catalog);
    assert.equal(textNode.nodeValue, "[官1] gpt-6-luna · High");
    textNode.nodeValue = `${fallback} · Low`;
    runtime.dispatchObserverMutations(trigger, [{ type: "characterData", target: textNode }]);
    assert.equal(textNode.nodeValue, "[官1] gpt-6-luna · Low");
    picker.model = "unknown-model";
    await runtime.patch.setCatalog(catalog);
    assert.equal(textNode.nodeValue, `${fallback} · Low`, "unknown selection must retain its native label");
    picker.model = second;
    textNode.nodeValue = fallback;
    runtime.dispatchObserverMutations(trigger, [{ type: "characterData", target: textNode }]);
    assert.equal(textNode.nodeValue, "[官2] gpt-6-luna");
    runtime.patch.dispose();
    assert.equal(textNode.nodeValue, fallback);
  });
}

test("composer trigger handles late catalogs and model changes from native labels", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const { trigger, textNode } = composerModelTrigger(body, "GPT-6");
  const runtime = await loadPatch(composerCatalog(), [statsigClient()], { documentBody: body, bridgeReady: false });
  assert.equal(textNode.nodeValue, "GPT-6");
  runtime.connectBridge();
  await runtime.patch.refresh();
  textNode.nodeValue = composerRouteModel;
  runtime.dispatchObserverMutations(trigger, [{ type: "characterData", target: textNode }]);
  assert.equal(textNode.nodeValue, "[主] gpt-6-astra");
  runtime.patch.dispose();
});

test("composer trigger prefixes unaliased single-account official models via data-model-selection-label", async () => {
  const catalog = {
    status: "ok",
    models: ["gpt-6.2-sol", "route-b/gpt-6.2-sol"],
    default_model: "gpt-6.2-sol",
    model_metadata: [
      {
        model: "gpt-6.2-sol",
        display_name: "[plus] gpt-6.2-sol",
        route_name: "官方账号",
        route_prefix: "plus",
        provider_id: "codey_router",
        route_provider_id: "codey-official-account-1",
        source_model: "gpt-6.2-sol",
        official_account: true,
      },
      {
        model: "route-b/gpt-6.2-sol",
        display_name: "[og] gpt-6.2-sol",
        route_name: "第三方",
        route_prefix: "og",
        provider_id: "codey_router",
        route_provider_id: "route-b",
        source_model: "gpt-6.2-sol",
      },
    ],
  };
  const body = new FakeElementCore("body", { connected: true });
  const trigger = body.appendChild(new FakeElementCore("button", {
    attributes: { "aria-haspopup": "menu" },
  }));
  const selectionSpan = trigger.appendChild(new FakeElementCore("span", {
    attributes: { "data-model-selection-label": "gpt-6.2-sol" },
  }));
  const moonIcon = selectionSpan.appendChild(new FakeElementCore("span", {
    attributes: { "aria-hidden": "true" },
  }));
  const moonNode = { nodeType: 3, nodeValue: "🌙", parentElement: moonIcon };
  moonIcon.childNodes = [moonNode];
  const labelSpan = selectionSpan.appendChild(new FakeElementCore("span"));
  const textNode = { nodeType: 3, nodeValue: "GPT-6.2 Sol", parentElement: labelSpan };
  labelSpan.childNodes = [textNode];
  Object.defineProperty(selectionSpan, "childNodes", { get: () => selectionSpan.children });
  const effortSpan = trigger.appendChild(new FakeElementCore("span"));
  const effortNode = { nodeType: 3, nodeValue: "高", parentElement: effortSpan };
  effortSpan.childNodes = [effortNode];
  Object.defineProperty(trigger, "childNodes", { get: () => trigger.children });

  const runtime = await loadPatch(catalog, [statsigClient()], { documentBody: body });
  assert.equal(textNode.nodeValue, "[plus] gpt-6.2-sol");
  assert.equal(moonNode.nodeValue, "🌙");
  assert.equal(effortNode.nodeValue, "高");

  selectionSpan.setAttribute("data-model-selection-label", "route-b/gpt-6.2-sol");
  textNode.nodeValue = "GPT-6.2 Sol";
  runtime.dispatchObserverMutations(trigger, [{ type: "characterData", target: textNode }]);
  assert.equal(textNode.nodeValue, "[og] gpt-6.2-sol");

  runtime.patch.dispose();
  assert.equal(textNode.nodeValue, "GPT-6.2 Sol");
});

test("composer trigger fallback stays inside popup buttons and handles historical models", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const active = composerModelTrigger(body, composerRouteModel, { reactPicker: false });
  const historical = composerModelTrigger(body, "route-mu5dql1a-5j3e97/retired-model · Low", { reactPicker: false });
  const unrelated = composerModelTrigger(body, "vendor/model", { reactPicker: false });
  const plain = composerModelTrigger(body, composerRouteModel);
  plain.trigger.removeAttribute("aria-haspopup");
  const turn = body.appendChild(new FakeElementCore("div", { attributes: { "data-turn-key": "turn" } }));
  const conversation = composerModelTrigger(turn, composerRouteModel);
  const runtime = await loadPatch(composerCatalog(), [statsigClient()], { documentBody: body });
  assert.equal(active.textNode.nodeValue, "[主] gpt-6-astra");
  assert.equal(historical.textNode.nodeValue, "[主] retired-model · Low");
  for (const control of [unrelated, plain, conversation]) {
    assert.equal(control.textNode.nodeValue, control.picker.model);
    assert.ok(!runtime.mutationObserverInstalls().some(entry => entry.target === control.trigger));
  }
  runtime.patch.dispose();
});

test("composer trigger handles mounting, removal and hot reload without full scans", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const runtime = await loadPatch(composerCatalog(), [statsigClient()], { documentBody: body });
  const scans = runtime.wildcardScanCount();
  const { trigger, textNode } = composerModelTrigger(body, composerRouteModel);
  runtime.dispatchObserverMutations(body, [{ type: "childList", target: body, addedNodes: [trigger], removedNodes: [] }]);
  assert.equal(textNode.nodeValue, "[主] gpt-6-astra");
  const observer = runtime.mutationObserverInstalls().find(entry => entry.target === trigger);
  trigger.remove();
  runtime.dispatchObserverMutations(body, [{ type: "childList", target: body, addedNodes: [], removedNodes: [trigger] }]);
  assert.equal(observer.observer.disconnected, true);
  assert.equal(textNode.nodeValue, composerRouteModel);
  body.appendChild(trigger);
  runtime.dispatchObserverMutations(body, [{ type: "childList", target: body, addedNodes: [trigger], removedNodes: [] }]);
  assert.equal(textNode.nodeValue, "[主] gpt-6-astra");
  assert.equal(runtime.wildcardScanCount(), scans);
  const previousObservers = [...runtime.mutationObserverInstalls()];
  runtime.patch.version = "previous";
  const nextPatch = await runtime.reload();
  assert.ok(previousObservers.every(entry => entry.observer.disconnected));
  assert.equal(textNode.nodeValue, "[主] gpt-6-astra");
  nextPatch.dispose();
  assert.equal(textNode.nodeValue, composerRouteModel);
  assert.ok(runtime.mutationObserverInstalls().every(entry => entry.observer.disconnected));
});

const subagentCatalog = (prefix = "官1") => ({
  status: "ok",
  models: [subagentRouteModel],
  default_model: subagentRouteModel,
  model_metadata: [{
    model: subagentRouteModel,
    display_name: `[${prefix}] gpt-6-luna`,
    route_name: "官方账号1",
    provider_id: "codey_router",
    route_provider_id: subagentRouteModel.split("/")[0],
    source_model: "gpt-6-luna",
  }],
});

for (const nativeSelectionOnly of [false, true]) {
  test(`slider model row shows the route short name (native: ${nativeSelectionOnly})`, async () => {
    const body = new FakeElementCore("body", { connected: true });
    const runtime = await loadPatch({ ...subagentCatalog(), native_selection_only: nativeSelectionOnly }, [statsigClient()], { documentBody: body, nativeSelectionOnly });
    const { trigger, textNode, effortNode, icon, picker } = composerModelTrigger(body, subagentRouteModel, { reactPicker: false });
    trigger.tagName = "DIV";
    trigger.removeAttribute("aria-haspopup");
    trigger.setAttribute("role", "menuitem");
    trigger.setAttribute("data-model-picker-view-toggle", "true");
    let clicks = 0;
    trigger.addEventListener("click", () => { clicks += 1; });
    runtime.dispatchObserverMutations(body, [{ type: "childList", target: body, addedNodes: [trigger], removedNodes: [] }]);
    assert.equal(textNode.nodeValue, "[官1] gpt-6-luna");
    assert.equal(effortNode.nodeValue, "极高");
    assert.equal(trigger.children[2], icon);
    assert.equal(picker.model, subagentRouteModel);
    trigger.dispatchEvent({ type: "click" });
    assert.equal(clicks, 1);
    textNode.nodeValue = "codey-official-account-deleted/gpt-6-sol";
    runtime.dispatchObserverMutations(trigger, [{ type: "characterData", target: textNode }]);
    assert.equal(textNode.nodeValue, "gpt-6-sol");
    textNode.nodeValue = subagentRouteModel;
    runtime.dispatchObserverMutations(trigger, [{ type: "characterData", target: textNode }]);
    await runtime.patch.setCatalog({ ...subagentCatalog("主"), native_selection_only: nativeSelectionOnly });
    assert.equal(textNode.nodeValue, "[主] gpt-6-luna");
    runtime.patch.dispose();
    assert.equal(textNode.nodeValue, subagentRouteModel);
  });
}

function subagentHeader(body, text) {
  const toolbar = body.appendChild(new FakeElementCore("div"));
  toolbar.className = "relative h-toolbar-pane border-b";
  const header = toolbar.appendChild(new FakeElementCore("div"));
  header.appendChild(new FakeElementCore("button", {
    attributes: { "aria-label": "Back to subagents" },
  }));
  const label = header.appendChild(new FakeElementCore("span"));
  label.className = "max-w-1/2 min-w-0 truncate text-xs text-tertiary select-none";
  label.textContent = text;
  return { toolbar, header, label };
}

test("mounted subagent headers use catalog labels without a startup resource patch", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const raw = `${subagentRouteModel} · 极高`;
  const { label } = subagentHeader(body, raw);
  const textNode = { nodeType: 3, nodeValue: raw, parentElement: label };
  label.firstChild = textNode;
  label.childNodes = [textNode];
  Object.defineProperty(label, "textContent", {
    get: () => textNode.nodeValue,
    set: () => assert.fail("the text node owned by React must be preserved"),
  });
  const thread = { model: subagentRouteModel, reasoningEffort: "xhigh" };
  label.__reactFiber$headerTest = { memoizedProps: thread };
  const runtime = await loadPatch(subagentCatalog(), [statsigClient()], { documentBody: body });
  assert.equal(label.textContent, "[官1] gpt-6-luna · 极高");
  assert.equal(thread.model, subagentRouteModel);
  assert.equal(runtime.patch.snapshot().models[0], subagentRouteModel);
  const observer = runtime.mutationObserverInstalls().find(entry => entry.target === label);
  assert.deepEqual(observer.options, { childList: true, characterData: true, subtree: true });
  runtime.patch.dispose();
  assert.equal(label.textContent, raw);
  assert.equal(observer.observer.disconnected, true);
});

test("subagent headers survive React text updates and route renames", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const { label } = subagentHeader(body, subagentRouteModel);
  const runtime = await loadPatch(subagentCatalog(), [statsigClient()], { documentBody: body });
  const nativeUpdate = (text) => {
    label.textContent = text;
    runtime.dispatchObserverMutations(label, [{
      type: "characterData", target: { parentElement: label },
    }]);
  };
  assert.equal(label.textContent, "[官1] gpt-6-luna");
  nativeUpdate(`${subagentRouteModel} · High`);
  assert.equal(label.textContent, "[官1] gpt-6-luna · High");
  nativeUpdate("[官1] gpt-6-luna · 中");
  assert.equal(label.textContent, "[官1] gpt-6-luna · 中");
  await runtime.patch.setCatalog(subagentCatalog("主"));
  assert.equal(label.textContent, "[主] gpt-6-luna · 中");
  nativeUpdate("vendor/custom-model · Low");
  assert.equal(label.textContent, "vendor/custom-model · Low");
  nativeUpdate("codey-official-account-deleted/gpt-6-sol · 极高");
  assert.equal(label.textContent, "gpt-6-sol · 极高");
  nativeUpdate(subagentRouteModel);
  assert.equal(label.textContent, "[主] gpt-6-luna");
  nativeUpdate(label.textContent);
  assert.equal(label.textContent, "[主] gpt-6-luna");
  runtime.patch.dispose();
  assert.equal(label.textContent, subagentRouteModel);
});

test("subagent headers observe late mounts and release removed labels without scanning turns", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const runtime = await loadPatch(subagentCatalog(), [statsigClient()], { documentBody: body });
  const scans = runtime.wildcardScanCount();
  const { toolbar, header, label } = subagentHeader(body, `${subagentRouteModel} · 中`);
  runtime.dispatchObserverMutations(body, [{
    type: "childList", target: body, addedNodes: [toolbar], removedNodes: [],
  }]);
  assert.equal(label.textContent, "[官1] gpt-6-luna · 中");
  const observer = runtime.mutationObserverInstalls().find(entry => entry.target === label);
  label.remove();
  runtime.dispatchObserverMutations(body, [{
    type: "childList", target: header, addedNodes: [], removedNodes: [label],
  }]);
  assert.equal(observer.observer.disconnected, true);
  assert.equal(label.textContent, `${subagentRouteModel} · 中`);
  header.appendChild(label);
  runtime.dispatchObserverMutations(body, [{
    type: "childList", target: header, addedNodes: [label], removedNodes: [],
  }]);
  assert.equal(label.textContent, "[官1] gpt-6-luna · 中");
  const turn = body.appendChild(new FakeElementCore("div", { attributes: { "data-turn-key": "turn" } }));
  const content = subagentHeader(turn, subagentRouteModel);
  runtime.dispatchObserverMutations(body, [{
    type: "childList", target: turn, addedNodes: [content.toolbar], removedNodes: [],
  }]);
  assert.equal(content.label.textContent, subagentRouteModel);
  assert.equal(runtime.mutationObserverInstalls().length, 3);
  assert.equal(runtime.wildcardScanCount(), scans);
  runtime.patch.dispose();
});

test("subagent header hot reload restores raw labels before reinstalling observers", async () => {
  const body = new FakeElementCore("body", { connected: true });
  const { label } = subagentHeader(body, `${subagentRouteModel} · 极高`);
  const runtime = await loadPatch(subagentCatalog(), [statsigClient()], { documentBody: body });
  const firstObservers = [...runtime.mutationObserverInstalls()];
  runtime.patch.version = "previous";
  const reloaded = await runtime.reload();
  assert.notEqual(reloaded, runtime.patch);
  assert.equal(label.textContent, "[官1] gpt-6-luna · 极高");
  assert.ok(firstObservers.every(entry => entry.observer.disconnected));
  reloaded.dispose();
  assert.equal(label.textContent, `${subagentRouteModel} · 极高`);
  assert.ok(runtime.mutationObserverInstalls().every(entry => entry.observer.disconnected));
});

for (const nativeSelectionOnly of [false, true]) {
  test(`subagent headers handle a late catalog without touching conversation content (native: ${nativeSelectionOnly})`, async () => {
    const body = new FakeElementCore("body", { connected: true });
    const { label } = subagentHeader(body, subagentRouteModel);
    const turn = body.appendChild(new FakeElementCore("div", { attributes: { "data-turn-key": "turn" } }));
    const content = subagentHeader(turn, subagentRouteModel);
    const unrelated = body.appendChild(new FakeElementCore("span"));
    unrelated.className = label.className;
    unrelated.textContent = subagentRouteModel;
    const runtime = await loadPatch({ ...subagentCatalog(), native_selection_only: nativeSelectionOnly }, [statsigClient()], {
      documentBody: body, bridgeReady: false, nativeSelectionOnly,
    });
    assert.equal(label.textContent, subagentRouteModel);
    runtime.connectBridge();
    await runtime.patch.refresh();
    assert.equal(label.textContent, "[官1] gpt-6-luna");
    assert.equal(content.label.textContent, subagentRouteModel);
    assert.equal(unrelated.textContent, subagentRouteModel);
    assert.equal(runtime.mutationObserverInstalls().length, 2);
    runtime.patch.dispose();
  });
}

test("historical reasoning belongs to its resume request and replaces copied default config", async () => {
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
    sessionModelBridge: ({ threadId }) => ({ status: "ok", threadId, model: "remote/shared", indexedModelProvider: "codey_router", modelProvider: "codey_router",
      ...(threadId === "legacy" ? {} : { reasoningEffort: threadId === "default" ? null : "high" }) }),
  });
  for (const [threadId, config, expected] of [
    ["high", { unrelated: true }, "high"],
    ["legacy", { unrelated: true, model_reasoning_effort: "low" }, "low"],
    ["default", { unrelated: true, model_reasoning_effort: "low" }, undefined],
    ["explicit", { model_reasoning_effort: "low" }, "high"],
  ]) {
    const params = Object.freeze({ threadId, model: null, config: Object.freeze(config) });
    const originalConfig = { ...config };
    const result = await runtime.patch.guardOutgoingRequest({ hostId: "local" }, "thread/resume", params,
      () => runtime.patch.rewriteOutgoingMessage(compactionRequest("thread/resume", params)));
    assert.equal(result.request.params.config?.model_reasoning_effort, expected);
    assert.equal(params.config, config);
    assert.deepEqual(config, originalConfig);
    if (threadId === "default") {
      assert.deepEqual(result.request.params.config, { unrelated: true });
      assert.equal(Object.hasOwn(result.request.params.config, "model_reasoning_effort"), false);
    }
    const nativeResult = { reasoningEffort: "medium", thread: { id: threadId, model: "remote/shared" } };
    assert.equal(runtime.patch.rewriteIncomingResult("thread/resume", nativeResult, "local").reasoningEffort, "medium");
  }
  assert.equal(runtime.patch.guardOutgoingRequest({ hostId: "remote" }, "thread/resume", { threadId: "high", model: null }, () => assert.fail()), null);
  runtime.patch.dispose();
});

test("an effort change after historical reading discards the stale resume effort", async () => {
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
    sessionModelBridge: ({ threadId }) => ({ status: "ok", threadId, model: "remote/shared",
      indexedModelProvider: "codey_router", modelProvider: "codey_router", reasoningEffort: "high" }),
  });
  const params = Object.freeze({ threadId: "after-read", model: null,
    config: Object.freeze({ model_reasoning_effort: "low", unrelated: true }) });
  const result = await runtime.patch.guardOutgoingRequest({ hostId: "local" }, "thread/resume", params, () => {
    runtime.patch.rewriteOutgoingMessage(compactionRequest("thread/settings/update",
      { threadId: "after-read", effort: "medium" }, "new-effort"));
    return runtime.patch.rewriteOutgoingMessage(compactionRequest("thread/resume", params));
  });
  assert.deepEqual(result.request.params.config, { unrelated: true });
  assert.equal(params.config.model_reasoning_effort, "low");
  runtime.patch.dispose();
});

test("an effort change during historical reading discards only the stale resume effort", async () => {
  let finish;
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
    sessionModelBridge: () => new Promise((resolve) => { finish = resolve; }),
  });
  const params = Object.freeze({ threadId: "effort-race", model: null,
    config: Object.freeze({ model_reasoning_effort: "low", unrelated: true }) });
  const pending = runtime.patch.guardOutgoingRequest({ hostId: "local" }, "thread/resume", params,
    () => runtime.patch.rewriteOutgoingMessage(compactionRequest("thread/resume", params)));
  await new Promise(setImmediate);
  runtime.patch.rewriteOutgoingMessage(compactionRequest("thread/settings/update", { threadId: "effort-race", effort: "medium" }, "effort-update"));
  finish({ status: "ok", threadId: "effort-race", model: "remote/shared", indexedModelProvider: "codey_router", modelProvider: "codey_router", reasoningEffort: "high" });
  const result = await pending;
  assert.equal(result.request.params.model, "remote/shared");
  assert.deepEqual(result.request.params.config, { unrelated: true });
  assert.equal(params.config.model_reasoning_effort, "low");
  runtime.patch.dispose();
});

test("a null effort update preserves the saved effort while reading history", async () => {
  let finish;
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
    sessionModelBridge: () => new Promise((resolve) => { finish = resolve; }),
  });
  const params = Object.freeze({ threadId: "effort-noop", model: null,
    config: Object.freeze({ model_reasoning_effort: "low", unrelated: true }) });
  const pending = runtime.patch.guardOutgoingRequest({ hostId: "local" }, "thread/resume", params,
    () => runtime.patch.rewriteOutgoingMessage(compactionRequest("thread/resume", params)));
  await new Promise(setImmediate);
  runtime.patch.rewriteOutgoingMessage(compactionRequest("thread/settings/update", { threadId: "effort-noop", model: null, effort: null }, "effort-noop"));
  finish({ status: "ok", threadId: "effort-noop", model: "remote/shared", indexedModelProvider: "codey_router", modelProvider: "codey_router", reasoningEffort: "high" });
  const result = await pending;
  assert.equal(result.request.params.model, "remote/shared");
  assert.deepEqual(result.request.params.config, { model_reasoning_effort: "high", unrelated: true });
  assert.equal(params.config.model_reasoning_effort, "low");
  runtime.patch.dispose();
});

test("recovered display clears when historical metadata is missing", async () => {
  let missing = false;
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
    sessionModelBridge: ({ threadId }) => missing ? { status: "missing", threadId }
      : { status: "ok", threadId, model: "remote/shared", indexedModelProvider: "codey_router", modelProvider: "codey_router" },
  });
  const params = { threadId: "evolving", model: null };
  const resume = () => runtime.patch.guardOutgoingRequest({ hostId: "local" }, "thread/resume", params,
    () => runtime.patch.rewriteOutgoingMessage(compactionRequest("thread/resume", params)));
  await resume();
  const display = () => runtime.patch.rewriteIncomingResult("thread/read", { model: "local/shared", thread: { id: "evolving", model: "local/shared" } }, "local").thread.model;
  assert.equal(display(), "remote/shared");
  missing = true;
  await resume();
  assert.equal(display(), "local/shared");
  assert.equal(runtime.patch.rewriteOutgoingMessage(compactionRequest("thread/start", {})).request.params.model, "local/shared");
  runtime.patch.dispose();
});

test("obsolete browser selections cannot override the authoritative native selection", async () => {
  const storage = memoryStorage();
  storage.setItem("codey.thread-model-selections.v1", JSON.stringify([["saved", "remote/shared"]]));
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], { storage,
    sessionModelBridge: ({ threadId }) => ({ status: "ok", threadId, model: "gpt-6-astra", indexedModelProvider: "codey_router", modelProvider: "codey_router" }),
  });
  const params = { threadId: "saved", model: "local/shared" };
  await runtime.patch.guardOutgoingRequest({ hostId: "local" }, "thread/resume", params,
    () => runtime.patch.rewriteOutgoingMessage(compactionRequest("thread/resume", params)));
  assert.equal(runtime.patch.rewriteOutgoingMessage(compactionRequest("thread/resume", params)).request.params.model, "gpt-6-astra");
  const result = { model: "local/shared", thread: { id: "saved", model: "local/shared" }, data: [{ id: "saved", model: "local/shared" }] };
  assert.equal(runtime.patch.rewriteIncomingResult("thread/read", result, "local").thread.model, "gpt-6-astra");
  assert.equal(runtime.patch.rewriteIncomingResult("thread/read", result, "remote-host"), result);
  runtime.patch.dispose();
});

test("remote host requests are left untouched by local model rewriting", async () => {
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()]);
  const detail = {
    ...compactionRequest("thread/settings/update", { threadId: "same-thread", model: "gpt-6-astra" }, "same-id"),
    hostId: "remote-host",
  };
  assert.equal(runtime.patch.rewriteOutgoingMessage(detail), detail);
  runtime.patch.dispose();
});

test("explicit absence of historical metadata falls back to default for frozen resume params", async () => {
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
    sessionModelBridge: ({ threadId }) => ({ status: "missing", threadId }),
  });
  runtime.patch.rewriteIncomingResult("thread/resume", compatibilityResumeResult("legacy"), "local");
  const params = Object.freeze({ threadId: "legacy", model: null });
  const result = await runtime.patch.guardOutgoingRequest({ hostId: "local" }, "thread/resume", params,
    () => runtime.patch.rewriteOutgoingMessage(compactionRequest("thread/resume", params)));
  assert.equal(result.request.params.model, "local/shared");
  runtime.patch.dispose();
});

test("a saved model from a deleted route is preserved without selecting the default", async () => {
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
    sessionModelBridge: () => ({ status: "ok", threadId: "deleted", model: "removed/unique-model", indexedModelProvider: "codey_router", modelProvider: "codey_router" }),
  });
  const params = { threadId: "deleted", model: "local/shared" };
  const result = await runtime.patch.guardOutgoingRequest({ hostId: "local" }, "thread/resume", params,
    () => runtime.patch.rewriteOutgoingMessage(compactionRequest("thread/resume", params)));
  assert.equal(result.request.params.model, "removed/unique-model");
  runtime.patch.dispose();
});

test("failed metadata reads preserve bindings and prevent a default resume", async () => {
  for (const failure of ["reject", "missing"]) {
    const storage = memoryStorage();
    storage.setItem("codey.thread-route-bindings.v1", JSON.stringify([["failed", { routeProviderId: "remote", sourceModel: "shared" }]]));
    const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
      storage,
      sessionModelBridge: () => failure === "reject" ? Promise.reject(new Error("unavailable")) : { status: "error" },
    });
    runtime.patch.rewriteIncomingResult("thread/resume", compatibilityResumeResult("failed"), "local");
    const before = storage.getItem("codey.thread-route-bindings.v1");
    await assert.rejects(runtime.patch.guardOutgoingRequest({ hostId: "local" }, "thread/resume", { threadId: "failed", model: "local/shared" },
      () => assert.fail("must not send default")), /会话保存的模型/);
    assert.equal(storage.getItem("codey.thread-route-bindings.v1"), before);
    runtime.patch.dispose();
  }
});

test("explicit resume models and settings changes take precedence over persisted metadata", async () => {
  let finish;
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
    sessionModelBridge: () => new Promise((resolve) => { finish = resolve; }),
  });
  const client = { hostId: "local" };
  assert.equal(runtime.patch.guardOutgoingRequest(client, "thread/resume", { threadId: "explicit", model: "remote/shared" }, () => assert.fail()), null);
  const params = { threadId: "race", model: "local/shared" };
  runtime.patch.rewriteIncomingResult("thread/resume", compatibilityResumeResult("race"), "local");
  const pending = runtime.patch.guardOutgoingRequest(client, "thread/resume", params,
    () => runtime.patch.rewriteOutgoingMessage(compactionRequest("thread/resume", params)));
  await new Promise(setImmediate);
  runtime.patch.rewriteOutgoingMessage(compactionRequest("thread/settings/update", { threadId: "race", model: "gpt-6-astra" }));
  finish({ status: "ok", threadId: "race", model: "remote/shared", modelProvider: "codey_router", reasoningEffort: "high" });
  const resumed = (await pending).request.params;
  assert.equal(resumed.model, "gpt-6-astra");
  assert.equal(resumed.config?.model_reasoning_effort, undefined);
  assert.equal(runtime.patch.rewriteIncomingResult("thread/resume", { model: "local/shared", thread: { id: "race", model: "local/shared" } }, "local").thread.model, "gpt-6-astra");
  assert.equal(runtime.patch.guardOutgoingRequest(client, "thread/resume", params, () => assert.fail()), null);
  runtime.patch.dispose();
});

test("portable guard waits for matching compaction and confirms before dispatch", async () => {
  const calls = [];
  let runtime;
  const client = { hostId: "local" };
  runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
    portableBridge: async (path) => {
      calls.push(path.split("/").at(-1));
      return path.endsWith("prepare") ? { status: "ok", required: true, token: "ticket" }
        : { status: "ok", state: "completed" };
    },
  });
  const notify = (method, id, turnId = "compact-turn") => runtime.dispatchWindowEvent("message", {
    data: { type: "mcp-notification", hostId: "local", method, params: { threadId: "portable", turnId, item: { type: "contextCompaction", id } } },
  });
  const result = runtime.patch.guardOutgoingRequest(client, "turn/start", { threadId: "portable", model: "remote/shared" },
    () => { calls.push("target"); return "sent"; }, async (method) => {
      calls.push(method);
      if (method === "thread/read") return { thread: { status: { type: "idle" } } };
      notify("item/completed", "old");
      notify("item/started", "current");
      notify("item/completed", "current");
      return {};
    });
  assert.equal(await result, "sent");
  assert.deepEqual(calls, ["prepare", "thread/read", "thread/compact/start", "status", "confirm", "target"]);
  runtime.patch.dispose();
});

test("portable prepare failures show the backend reason without dispatching or changing the route", async () => {
  const fallback = "无法确认任务的原线路，请稍后重试。";
  const reason = "原账号额度已用完，请检查账号状态后重试。";
  const responses = [
    [{ status: "failed", message: reason }, reason],
    [{ status: "failed", message: `  ${reason}\n` }, reason],
    ...[undefined, null, "", " \n ", 42, { detail: reason }].map((message) => [{ status: "failed", message }, fallback]),
    ...[null, {}, "failed", { status: "unknown", message: reason }, { status: "ok", message: reason }, { status: "ok", required: "false", message: reason }].map((response) => [response, fallback]),
  ];
  for (const [response, expected] of responses) {
    const storage = memoryStorage();
    storage.setItem("codey.thread-route-bindings.v1", JSON.stringify([
      ["failed-prepare", { routeProviderId: "local", sourceModel: "shared" }],
    ]));
    const body = new FakeElementCore("body");
    const calls = [];
    const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
      storage, documentBody: body,
      portableBridge: async (path) => { calls.push(path); return response; },
    });
    try {
      const before = storage.getItem("codey.thread-route-bindings.v1");
      assert.ok(before, "the original route is persisted before attempting the switch");
      await assert.rejects(runtime.patch.guardOutgoingRequest({ hostId: "local" }, "turn/start",
        { threadId: "failed-prepare", model: "remote/shared" },
        () => assert.fail("must not dispatch the turn"),
        () => assert.fail("must not read or compact the thread")), { message: expected });
      assert.deepEqual(calls, ["/session/portable-compaction/prepare"], "a response without a token must not be cancelled");
      assert.equal(storage.getItem("codey.thread-route-bindings.v1"), before);
      const notice = body.children.find((child) => child.id === "codey-provider-mismatch-notice");
      assert.equal(notice?.getAttribute("role"), "alert");
      assert.equal(notice?.textContent, expected);
    } finally {
      runtime.patch.dispose();
    }
  }
});

test("native Resume collaboration models route preparation and dispatch to the selected account", async () => {
  for (const [freshMenuIntent, topModel] of [[false, null], [false, undefined], [false, "codey-official-account-a/shared"], [true, null]]) {
    const routes = ["codey-official-account-a", "codey-official-account-b"];
    const models = routes.map((route) => `${route}/shared`);
    const storage = memoryStorage();
    storage.setItem("codey.thread-route-bindings.v1", JSON.stringify([
      ["native-resume", { routeProviderId: routes[0], sourceModel: "shared" }],
    ]));
    const prepares = [];
    const runtime = await loadPatch({
      status: "ok", models, default_model: models[0],
      model_metadata: models.map((model, index) => ({ model, source_model: "shared",
        route_provider_id: routes[index], provider_id: "codey_router", official_account: true })),
    }, [statsigClient()], { storage,
      portableBridge: async (path, target) => { prepares.push({ path, target }); return { status: "ok", required: false }; },
    });
    runtime.patch.rewriteIncomingResult("thread/resume", compatibilityResumeResult("native-resume"), "local");
    if (freshMenuIntent) runtime.dispatchDocumentEvent("pointerdown", { target: {
      closest: () => ({ dataset: { codeyRouteModel: models[1] } }),
    } });
    const settings = Object.freeze({ model: models[freshMenuIntent ? 0 : 1], reasoning_effort: "high", developer_instructions: "keep", extra: true });
    const collaborationMode = Object.freeze({ mode: "default", settings, extraMode: "preserved" });
    const params = Object.freeze({ threadId: "native-resume", ...(topModel === undefined ? {} : { model: topModel }), collaborationMode,
      responsesapiClientMetadata: Object.freeze({ codey_route: routes[0], trace: "keep" }),
      input: Object.freeze([{ type: "text", text: "continue" }]) });
    const before = storage.getItem("codey.thread-route-bindings.v1");
    let sent;
    const pending = runtime.patch.guardOutgoingRequest({ hostId: "local" }, "turn/start", params, () => {
      assert.equal(storage.getItem("codey.thread-route-bindings.v1"), before, "preflight must not commit the selection");
      sent = runtime.patch.rewriteOutgoingMessage(compactionRequest("turn/start", params));
    });
    await pending;
    assert.deepEqual(prepares, [{ path: "/session/portable-compaction/prepare", target: {
      threadId: "native-resume", targetProviderId: routes[1], targetModel: "shared",
    } }]);
    assert.equal(sent.request.params.model, models[1]);
    assert.deepEqual(sent.request.params.collaborationMode, { ...collaborationMode, settings: { ...settings, model: models[1] } });
    assert.deepEqual(sent.request.params.responsesapiClientMetadata, { codey_route: routes[1], trace: "keep" });
    assert.equal(runtime.patch.isBlockedOutgoingMessage(sent), false);
    const again = runtime.patch.rewriteOutgoingMessage(JSON.parse(JSON.stringify(sent)));
    assert.deepEqual(again.request.params, sent.request.params);
    assert.equal(params.model, topModel);
    assert.equal(params.collaborationMode, collaborationMode);
    assert.equal(settings.model, models[freshMenuIntent ? 0 : 1]);
    runtime.patch.dispose();
  }
});

test("invalid collaboration selections cannot inherit old requested routes or defaults", async () => {
  for (const model of ["missing/shared", "deleted/shared", "codey-official-account-deleted/shared", "", "  ", 42, null]) {
    const storage = memoryStorage();
    for (const key of ["codey.thread-route-bindings.v1", "codey.thread-requested-routes.v1"]) storage.setItem(key, JSON.stringify([
      ["invalid-mode", { routeProviderId: "local", sourceModel: "shared" }],
    ]));
    const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], { storage });
    runtime.patch.rewriteIncomingResult("thread/resume", compatibilityResumeResult("invalid-mode"), "local");
    const params = { threadId: "invalid-mode", model: "local/shared", collaborationMode: { mode: "plan", settings: { model } },
      responsesapiClientMetadata: { codey_route: "local", trace: "keep" } };
    const sent = runtime.patch.rewriteOutgoingMessage(compactionRequest("turn/start", params)).request.params;
    assert.equal(sent.model, model);
    assert.equal(sent.collaborationMode.settings.model, model);
    assert.deepEqual(sent.responsesapiClientMetadata, { trace: "keep" });
    runtime.patch.dispose();
  }
});

test("ambiguous collaboration raw models do not guess an account without route evidence", async () => {
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()]);
  const params = { threadId: "unbound-mode", model: null, collaborationMode: { mode: "default", settings: { model: "shared" } } };
  assert.equal(runtime.patch.guardOutgoingRequest({ hostId: "local" }, "turn/start", params, () => assert.fail()), null);
  const actual = runtime.patch.rewriteOutgoingMessage(compactionRequest("turn/start", params)).request.params;
  assert.equal(actual.model, "shared");
  assert.equal(actual.responsesapiClientMetadata, undefined);
  assert.equal(actual.collaborationMode.settings.model, "shared");
  runtime.patch.dispose();
});

test("native selection mode leaves collaboration models untouched", async () => {
  const runtime = await loadPatch({ status: "ok", native_selection_only: true, native_model_provider: "openai",
    models: ["gpt-6-astra"], default_model: "gpt-6-astra" }, [statsigClient()], { nativeSelectionOnly: true });
  const collaborationMode = Object.freeze({ mode: "plan", settings: Object.freeze({ model: "gpt-6-astra", reasoning_effort: "high" }) });
  const params = Object.freeze({ threadId: "native-mode", model: null, collaborationMode });
  const actual = runtime.patch.rewriteOutgoingMessage(compactionRequest("turn/start", params)).request.params;
  assert.equal(actual, params);
  runtime.patch.dispose();
});

test("portable guard blocks busy threads and retains source selection", async () => {
  const storage = memoryStorage();
  const calls = [];
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], { storage,
    portableBridge: async (path) => { calls.push(path); return { status: "ok", required: true, token: "busy" }; },
  });
  const before = storage.getItem("codey.thread-route-bindings.v1");
  await assert.rejects(runtime.patch.guardOutgoingRequest({ hostId: "local" }, "turn/start", { threadId: "busy", model: "remote/shared" },
    () => assert.fail("must not send target"), async () => ({ thread: { status: { type: "active" } } })), /任务仍在运行/);
  assert.equal(storage.getItem("codey.thread-route-bindings.v1"), before);
  assert.ok(calls.some((path) => path.endsWith("cancel")));
  runtime.patch.dispose();
});

test("portable guard serializes a thread and disposal stops pending dispatch", async () => {
  let resolvePrepare;
  let prepares = 0;
  const cancellations = [];
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
    portableBridge: (path, params) => {
      if (path.endsWith("cancel")) { cancellations.push(params.token); return Promise.resolve({ status: "ok" }); }
      prepares++;
      return new Promise((resolve) => { resolvePrepare = resolve; });
    },
  });
  const client = { hostId: "local" };
  const first = runtime.patch.guardOutgoingRequest(client, "turn/start", { threadId: "serial", model: "remote/shared" }, () => assert.fail("disposed"));
  const second = runtime.patch.guardOutgoingRequest(client, "turn/start", { threadId: "serial", model: "local/shared" }, () => assert.fail("disposed"));
  await new Promise(setImmediate);
  assert.equal(prepares, 1);
  const rejected = Promise.all([assert.rejects(first, /已重新加载/), assert.rejects(second, /已重新加载/)]);
  runtime.patch.dispose();
  resolvePrepare({ status: "ok", required: true, token: "late-ticket" });
  await rejected;
  assert.equal(prepares, 1);
  assert.deepEqual(cancellations, ["late-ticket"]);
});

test("portable guard bypasses compaction when backend says no ticket and blocks failed summaries", async () => {
  for (const required of [false, true]) {
    const calls = [];
    const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
      portableBridge: async (path) => {
        calls.push(path.split("/").at(-1));
        return path.endsWith("prepare") ? { status: "ok", required, token: required ? "failed" : undefined }
          : { status: "ok", state: "failed" };
      },
    });
    const pending = runtime.patch.guardOutgoingRequest({ hostId: "local" }, "turn/start", { threadId: "test", model: "remote/shared" },
      () => { calls.push("target"); return true; }, async (method) => {
        calls.push(method);
        return { thread: { status: { type: "idle" } } };
      });
    if (required) {
      await assert.rejects(pending, /交接摘要未完成/);
      assert.ok(!calls.includes("target"));
      assert.ok(calls.includes("cancel"));
    } else {
      assert.equal(await pending, true);
      assert.deepEqual(calls, ["prepare", "target"]);
    }
    runtime.patch.dispose();
  }
});

test("native selection without local router never requests portable preparation", async () => {
  const runtime = await loadPatch({ status: "ok", native_selection_only: true, native_model_provider: "openai", models: ["gpt-6-astra"], default_model: "gpt-6-astra" }, [statsigClient()], {
    nativeSelectionOnly: true,
    portableBridge: () => assert.fail("native provider has no local router"),
  });
  assert.equal(runtime.patch.guardOutgoingRequest({ hostId: "local" }, "turn/start", { threadId: "native", model: "gpt-6-astra" }, () => assert.fail("caller handles unguarded requests")), null);
  runtime.patch.dispose();
});

const portableDeferred = () => {
  let resolve, reject;
  const promise = new Promise((accept, fail) => { resolve = accept; reject = fail; });
  return { promise, resolve, reject };
};
const flushPortable = () => new Promise(setImmediate);
async function portableStopHarness(_entry, options = {}) {
  const sent = [];
  let runtime;
  const transport = (method, params, hostId) => {
    sent.push({ method, params, hostId });
    if (options.send) return options.send(method, params, hostId);
    return Promise.resolve({ sent: method });
  };
  const client = {
    hostId: "local",
    enqueueRequest(method, params) {
      return transport(method, params, this.hostId);
    },
  };
  const body = new FakeElementCore("body");
  runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
    ...options, cachedRequestClient: client, documentBody: body,
  });
  const dispatch = (method, params, hostId = "local") => {
    const guarded = runtime.patch.guardOutgoingRequest(
      { hostId },
      method,
      params,
      () => transport(method, params, hostId),
      (reqMethod, reqParams) => client.enqueueRequest(reqMethod, reqParams),
    );
    return guarded ?? transport(method, params, hostId);
  };
  return { ...runtime, dispatch, sent, body };
}

for (const entry of ["direct"]) {
  test(`${entry} stop waits for active compaction before retrying token cleanup`, async () => {
    const interrupt = portableDeferred();
    let preparations = 0, cancellations = 0, state = "prepared";
    const runtime = await portableStopHarness(entry, {
      portableBridge: async (path) => {
        if (path.endsWith("prepare")) return ++preparations === 1
          ? { status: "ok", required: true, token: "running-token" }
          : { status: "ok", required: false };
        if (path.endsWith("interrupt")) return interrupt.promise;
        if (path.endsWith("status")) return { status: "ok", state };
        if (path.endsWith("cancel")) {
          cancellations++;
          return state === "running" ? { status: "failed", message: "仍在执行" } : { status: "ok" };
        }
        assert.fail(path);
      },
      send: async (method) => {
        if (method === "thread/read") return { thread: { status: "idle" } };
        if (method === "thread/compact/start") state = "running";
        return { sent: method };
      },
    });
    try {
      const original = runtime.dispatch("turn/start", { threadId: "running-stop", model: "remote/shared" });
      const cancelled = assert.rejects(original, { name: "AbortError" });
      await flushPortable();
      assert.equal(state, "running");
      await runtime.dispatch("turn/interrupt", { threadId: "running-stop", turnId: "native" });
      await cancelled;
      const edited = runtime.dispatch("turn/start", { threadId: "running-stop", model: "local/shared" });
      await flushPortable();
      assert.equal(cancellations, 1, "running tickets reject an early token cleanup");
      state = "failed";
      interrupt.resolve({ status: "ok" });
      assert.deepEqual(await edited, { sent: "turn/start" });
      assert.equal(cancellations, 2, "cleanup is retried only after the active request has stopped");
      assert.equal(runtime.sent.filter((call) => call.method === "turn/start").length, 1);
    } finally { runtime.patch.dispose(); }
  });
}

for (const entry of ["direct"]) {
  test(`${entry} stop cancels every queued send and waits for late prepare cleanup before a new send`, async () => {
    const prepare = portableDeferred(), interrupt = portableDeferred(), cancel = portableDeferred();
    const calls = [];
    const runtime = await portableStopHarness(entry, { portableBridge: (path, params, bridgeOptions) => {
      const action = path.split("/").at(-1);
      calls.push({ action, params });
      if (action === "prepare") return calls.filter((call) => call.action === action).length === 1
        ? prepare.promise : Promise.resolve({ status: "ok", required: false });
      if (action === "interrupt") {
        assert.equal(bridgeOptions?.timeoutMs, 10_000, "the bridge allows the backend's five-second cleanup window");
        return interrupt.promise;
      }
      if (action === "cancel") return cancel.promise;
      assert.fail(action);
    } });
    const pending = ["original", "queued-a", "queued-b"].map((text) => runtime.dispatch("turn/start", {
      threadId: "stop-queue", model: "remote/shared", input: [{ text }],
    }));
    const rejected = Promise.all(pending.map((promise) => assert.rejects(promise, { name: "AbortError", message: "发送已取消" })));
    await flushPortable();
    const stopParams = Object.freeze({ threadId: "stop-queue", turnId: "original-native-turn" });
    assert.deepEqual(await runtime.dispatch("turn/interrupt", stopParams), { sent: "turn/interrupt" });
    await rejected;
    assert.equal(runtime.sent.length, 1, "native stop is sent before any cleanup service responds");
    assert.equal(runtime.sent[0].params, stopParams, "the original native turn id is preserved");
    const edited = runtime.dispatch("turn/start", { threadId: "stop-queue", model: "local/shared", input: [{ text: "edited" }] });
    const other = runtime.dispatch("turn/start", { threadId: "other-thread", model: "local/shared" });
    assert.deepEqual(await other, { sent: "turn/start" }, "another thread remains independent");
    interrupt.resolve({ status: "ok" });
    await flushPortable();
    assert.equal(calls.filter((call) => call.action === "prepare" && call.params.threadId === "stop-queue").length, 1);
    prepare.resolve({ status: "ok", required: true, token: "late-token" });
    await flushPortable();
    assert.deepEqual(calls.filter((call) => call.action === "cancel").map((call) => call.params), [{ threadId: "stop-queue", token: "late-token" }]);
    assert.equal(runtime.sent.filter((call) => call.params.threadId === "stop-queue").length, 1, "late token cancellation is a barrier too");
    cancel.resolve({ status: "ok" });
    assert.deepEqual(await edited, { sent: "turn/start" });
    assert.equal(runtime.sent.at(-1).params.input[0].text, "edited");
    assert.equal(calls.filter((call) => call.action === "interrupt").length, 1, "nested gates share the same interrupt");
    assert.equal(runtime.body.children.some((child) => child.id === "codey-provider-mismatch-notice"), false);
    runtime.patch.dispose();
  });

  for (const stage of ["read", "compact", "status", "poll", "confirm"]) {
    test(`${entry} stop during ${stage} prevents a late dispatch and preserves the next generation`, async () => {
      const delayed = portableDeferred();
      const calls = [];
      let runtime, preparations = 0;
      const notify = () => {
        for (const method of ["item/started", "item/completed"]) runtime.dispatchWindowEvent("message", {
          data: { type: "mcp-notification", hostId: "local", method, params: {
            threadId: "stage-stop", turnId: "compaction-turn", item: { type: "contextCompaction", id: "item" },
          } },
        });
      };
      runtime = await portableStopHarness(entry, {
        portableBridge: async (path) => {
          const action = path.split("/").at(-1);
          calls.push(action);
          if (action === "prepare") return { status: "ok", required: ++preparations === 1, token: "old-token" };
          if (action === stage) return delayed.promise;
          if (action === "status") return { status: "ok", state: stage === "poll" ? "running" : "completed" };
          return { status: "ok" };
        },
        send: async (method) => {
          calls.push(method);
          if (method === "thread/read") return stage === "read" ? delayed.promise : { thread: { status: "idle" } };
          if (method === "thread/compact/start") {
            if (stage === "compact") return delayed.promise;
            notify();
          }
          return { sent: method };
        },
      });
      const original = runtime.dispatch("turn/start", { threadId: "stage-stop", model: "remote/shared" });
      const rejected = assert.rejects(original, { name: "AbortError" });
      await flushPortable();
      assert.ok(calls.includes({ read: "thread/read", compact: "thread/compact/start", poll: "status" }[stage] || stage), `${stage} must be reached`);
      await runtime.dispatch("turn/interrupt", { threadId: "stage-stop", turnId: "user-turn" });
      await rejected;
      const newer = runtime.dispatch("turn/start", { threadId: "stage-stop", model: "local/shared", input: [{ text: "new" }] });
      assert.deepEqual(await newer, { sent: "turn/start" });
      delayed.resolve(stage === "read" ? { thread: { status: "idle" } } : { status: "ok", state: "completed" });
      await flushPortable();
      assert.equal(runtime.sent.filter((call) => call.method === "turn/start").length, 1);
      assert.equal(calls.filter((action) => action === "cancel").length, 1);
      assert.equal(runtime.body.children.some((child) => child.id === "codey-provider-mismatch-notice"), false);
      runtime.patch.dispose();
    });
  }

  test(`${entry} stop cancels a historical model restore without applying its late result`, async () => {
    const saved = portableDeferred();
    const storage = memoryStorage();
    const runtime = await portableStopHarness(entry, { storage, sessionModelBridge: () => saved.promise });
    const resume = runtime.dispatch("thread/resume", { threadId: "restore-stop", model: "local/shared" });
    const rejected = assert.rejects(resume, { name: "AbortError" });
    await flushPortable();
    await runtime.dispatch("turn/interrupt", { threadId: "restore-stop", turnId: "native" });
    await rejected;
    await runtime.dispatch("turn/start", { threadId: "restore-stop", model: "gpt-6-astra" });
    const before = storage.getItem("codey.thread-route-bindings.v1");
    saved.resolve({ status: "ok", threadId: "restore-stop", model: "remote/shared", modelProvider: "codey_router", reasoningEffort: "high" });
    await flushPortable();
    assert.equal(storage.getItem("codey.thread-route-bindings.v1"), before);
    assert.equal(runtime.sent.some((call) => call.method === "thread/resume"), false);
    runtime.patch.dispose();
  });

  for (const rejectedBridge of [false, true]) {
    test(`${entry} cleanup failure still sends native stop and explicit sends can retry (${rejectedBridge})`, async () => {
      let interrupts = 0;
      const runtime = await portableStopHarness(entry, { portableBridge: async (path) => {
        if (path.endsWith("interrupt")) {
          if (++interrupts === 3) return { status: "ok" };
          if (rejectedBridge) throw new Error("清理服务暂时不可用");
          return { status: "failed", message: "摘要仍在退出" };
        }
        return { status: "ok", required: false };
      } });
      const params = { threadId: "failed-stop", turnId: "keep-native-id" };
      assert.deepEqual(await runtime.dispatch("turn/interrupt", params), { sent: "turn/interrupt" });
      await flushPortable();
      assert.equal(runtime.body.children.some((child) => child.id === "codey-provider-mismatch-notice"), false, "stop failures do not show a route failure notice");
      await assert.rejects(runtime.dispatch("turn/start", { threadId: "failed-stop", model: "local/shared" }), /上次停止后的摘要清理未完成.*请再次发送重试/);
      assert.equal(runtime.sent.length, 1);
      assert.deepEqual(await runtime.dispatch("turn/start", { threadId: "failed-stop", model: "remote/shared" }), { sent: "turn/start" });
      assert.equal(interrupts, 3);
      assert.equal(runtime.sent[0].params, params);
      runtime.patch.dispose();
    });
  }

  test(`${entry} remote and wrapped remote stop do not cancel local pending requests`, async () => {
    const prepare = portableDeferred();
    const calls = [];
    const runtime = await portableStopHarness(entry, { portableBridge: (path) => {
      calls.push(path);
      return prepare.promise;
    } });
    const local = runtime.dispatch("turn/start", { threadId: "same-id", model: "local/shared" });
    await flushPortable();
    await runtime.dispatch("turn/interrupt", { threadId: "same-id", turnId: "remote" }, "remote-host");
    prepare.resolve({ status: "ok", required: false });
    assert.deepEqual(await local, { sent: "turn/start" });
    assert.deepEqual(calls, ["/session/portable-compaction/prepare"]);
    runtime.patch.dispose();
  });
}

test("native selection mode sends stop without invoking the portable service", async () => {
  const runtime = await portableStopHarness("direct", { nativeSelectionOnly: true,
    portableBridge: () => assert.fail("native selection cannot use portable cleanup"),
  });
  const params = { threadId: "native", turnId: "native-turn" };
  await runtime.dispatch("turn/interrupt", params);
  assert.equal(runtime.sent[0].params, params);
  runtime.patch.dispose();
});

for (const entry of ["direct"]) {
  test(`${entry} stop cancels a queue behind an already sent request without waiting for its reply`, async () => {
    const sentTurn = portableDeferred(), newPrepare = portableDeferred();
    let prepares = 0, turns = 0;
    const runtime = await portableStopHarness(entry, {
      portableBridge: (path) => path.endsWith("prepare") && ++prepares === 2 ? newPrepare.promise
        : Promise.resolve({ status: "ok", required: false }),
      send: (method) => method === "turn/start" && ++turns === 1 ? sentTurn.promise : Promise.resolve({ sent: method }),
    });
    const original = runtime.dispatch("turn/start", { threadId: "sent-stop", model: "local/shared" });
    await flushPortable();
    const queued = runtime.dispatch("turn/start", { threadId: "sent-stop", model: "local/shared" });
    const rejected = assert.rejects(queued, { name: "AbortError" });
    await runtime.dispatch("turn/interrupt", { threadId: "sent-stop", turnId: "native" });
    await rejected;
    const edited = runtime.dispatch("turn/start", { threadId: "sent-stop", model: "remote/shared" });
    await flushPortable();
    assert.equal(prepares, 2, "a sent request's pending native reply does not hold the cleanup barrier");
    sentTurn.resolve({ sent: "original" });
    assert.deepEqual(await original, { sent: "original" }, "stop does not cancel an already sent request promise");
    newPrepare.resolve({ status: "ok", required: false });
    assert.deepEqual(await edited, { sent: "turn/start" });
    assert.equal(turns, 2, "the older finally must not resume the cancelled queue");
    runtime.patch.dispose();
  });

  test(`${entry} a failed late token cancellation blocks sending and retries on the next explicit send`, async () => {
    const prepare = portableDeferred();
    let prepares = 0, cancels = 0;
    const runtime = await portableStopHarness(entry, { portableBridge: async (path) => {
      if (path.endsWith("prepare")) return ++prepares === 1 ? prepare.promise : { status: "ok", required: false };
      if (path.endsWith("cancel")) return { status: ++cancels === 1 ? "failed" : "ok" };
      return { status: "ok" };
    } });
    const original = runtime.dispatch("turn/start", { threadId: "cancel-failure", model: "local/shared" });
    const rejected = assert.rejects(original, { name: "AbortError" });
    await flushPortable();
    await runtime.dispatch("turn/interrupt", { threadId: "cancel-failure", turnId: "native" });
    await rejected;
    const edited = runtime.dispatch("turn/start", { threadId: "cancel-failure", model: "remote/shared" });
    const blocked = assert.rejects(edited, /摘要清理未完成.*凭据清理尚未确认/);
    prepare.resolve({ status: "ok", required: true, token: "retry-token" });
    await blocked;
    assert.equal(prepares, 1);
    assert.deepEqual(await runtime.dispatch("turn/start", { threadId: "cancel-failure", model: "remote/shared" }), { sent: "turn/start" });
    assert.equal(cancels, 2, "explicit send retries the same failed token cancellation");
    runtime.patch.dispose();
  });

  test(`${entry} stop survives a missing bridge and a later explicit send retries after reconnection`, async () => {
    const runtime = await portableStopHarness(entry, { bridgeReady: false });
    await runtime.dispatch("turn/interrupt", { threadId: "disconnected", turnId: "native" });
    await flushPortable();
    runtime.connectBridge();
    await runtime.patch.refresh();
    assert.deepEqual(await runtime.dispatch("turn/start", { threadId: "disconnected", model: "local/shared" }), { sent: "turn/start" });
    runtime.patch.dispose();
  });

  test(`${entry} disposal cancels pending sends and handles a late rejected prepare`, async () => {
    const prepare = portableDeferred();
    const calls = [];
    const runtime = await portableStopHarness(entry, { portableBridge: (path) => {
      calls.push(path);
      return prepare.promise;
    } });
    const pending = runtime.dispatch("turn/start", { threadId: "dispose-stop", model: "local/shared" });
    const rejected = assert.rejects(pending, /已重新加载/);
    await flushPortable();
    runtime.patch.dispose();
    await rejected;
    prepare.reject(new Error("late bridge failure"));
    await flushPortable();
    assert.equal(runtime.sent.length, 0);
    assert.deepEqual(calls, ["/session/portable-compaction/prepare"]);
    assert.equal(runtime.patch.guardOutgoingRequest({ hostId: "local" }, "turn/interrupt", { threadId: "dispose-stop" }, () => {}), null);
    await flushPortable();
    assert.equal(calls.length, 1, "a disposed gate must not initiate new cleanup work");
  });
}

test("a stop during reentry cannot let a distinct send bypass cleanup or reuse an old approval", async () => {
  const interruption = portableDeferred();
  const client = { hostId: "local" };
  let prepares = 0, newer;
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], { cachedRequestClient: client,
    portableBridge: async (path) => {
      if (path.endsWith("interrupt")) return interruption.promise;
      if (path.endsWith("prepare")) prepares++;
      return { status: "ok", required: false };
    },
  });
  const originalParams = { threadId: "reentry-stop", model: "local/shared" };
  let approved;
  await runtime.patch.guardOutgoingRequest(client, "turn/start", originalParams, () => {
    approved = runtime.patch.rewriteOutgoingMessage(compactionRequest("turn/start", originalParams));
    assert.equal(runtime.patch.guardOutgoingRequest(client, "turn/start", approved.request.params, () => assert.fail("reentry should bypass")), null);
    assert.equal(runtime.patch.guardOutgoingRequest(client, "turn/interrupt", { threadId: "reentry-stop", turnId: "native" }), null);
    newer = runtime.patch.guardOutgoingRequest(client, "turn/start", { threadId: "reentry-stop", model: "remote/shared" }, () => "new");
    assert.ok(newer instanceof Promise, "a different request during reentry still goes through the queue");
  });
  await flushPortable();
  assert.equal(prepares, 1);
  const repeated = runtime.patch.guardOutgoingRequest(client, "turn/start", approved.request.params, () => "repeated");
  assert.ok(repeated instanceof Promise, "a previously approved object cannot bypass a later generation");
  interruption.resolve({ status: "ok" });
  assert.equal(await newer, "new");
  assert.equal(await repeated, "repeated");
  assert.equal(prepares, 3);
  runtime.patch.dispose();
});

for (const entry of ["direct"]) {
  test(`${entry} even a turn with no portable target waits for the preceding stop cleanup`, async () => {
    const interruption = portableDeferred();
    let prepares = 0;
    const runtime = await portableStopHarness(entry, { portableBridge: async (path) => {
      if (path.endsWith("interrupt")) return interruption.promise;
      prepares++;
      return { status: "ok", required: false };
    } });
    await runtime.dispatch("turn/interrupt", { threadId: "no-target", turnId: "native" });
    const pending = runtime.dispatch("turn/start", { threadId: "no-target", model: null,
      collaborationMode: { mode: "default", settings: { model: "shared" } },
    });
    await flushPortable();
    assert.equal(runtime.sent.length, 1);
    interruption.resolve({ status: "ok" });
    assert.deepEqual(await pending, { sent: "turn/start" });
    assert.equal(prepares, 0, "waiting for cleanup does not guess a portable target");
    runtime.patch.dispose();
  });

  test(`${entry} stop while a failed preflight is cleaning up suppresses its late failure notice`, async () => {
    const cancellation = portableDeferred();
    let cancelling = false;
    const runtime = await portableStopHarness(entry, {
      portableBridge: async (path) => {
        if (path.endsWith("prepare")) return { status: "ok", required: true, token: "busy-token" };
        if (path.endsWith("cancel")) { cancelling = true; return cancellation.promise; }
        return { status: "ok" };
      },
      send: async () => ({ thread: { status: "active" } }),
    });
    const pending = runtime.dispatch("turn/start", { threadId: "busy-cleanup", model: "local/shared" });
    const rejected = assert.rejects(pending, { name: "AbortError" });
    await flushPortable();
    assert.equal(cancelling, true);
    await runtime.dispatch("turn/interrupt", { threadId: "busy-cleanup", turnId: "native" });
    await rejected;
    cancellation.resolve({ status: "ok" });
    await flushPortable();
    assert.equal(runtime.body.children.some((child) => child.id === "codey-provider-mismatch-notice"), false);
    runtime.patch.dispose();
  });
}

for (const entry of ["direct"]) {
  test(`${entry} stop between observing a prepare token and resuming its caller still cancels that token`, async () => {
    let runtime, scheduledStop = false, prepares = 0;
    const cancelled = [];
    const prepared = { status: "ok", required: true, get token() {
      if (!scheduledStop) {
        scheduledStop = true;
        queueMicrotask(() => { void runtime.dispatch("turn/interrupt", { threadId: "observed-token", turnId: "native" }); });
      }
      return "observed-token";
    } };
    runtime = await portableStopHarness(entry, { portableBridge: async (path, params) => {
      if (path.endsWith("prepare")) return ++prepares === 1 ? prepared : { status: "ok", required: false };
      if (path.endsWith("cancel")) cancelled.push(params.token);
      return { status: "ok" };
    } });
    await assert.rejects(runtime.dispatch("turn/start", { threadId: "observed-token", model: "local/shared" }), { name: "AbortError" });
    await flushPortable();
    assert.deepEqual(cancelled, ["observed-token"]);
    assert.deepEqual(await runtime.dispatch("turn/start", { threadId: "observed-token", model: "remote/shared" }), { sent: "turn/start" });
    assert.equal(runtime.body.children.some((child) => child.id === "codey-provider-mismatch-notice"), false);
    runtime.patch.dispose();
  });

  test(`${entry} an unanswered prepare has a bounded cleanup barrier and keeps its thread blocked`, async () => {
    const prepare = portableDeferred();
    let prepares = 0;
    const runtime = await portableStopHarness(entry, { portableBridge: (path, params) => {
      if (path.endsWith("prepare")) {
        prepares++;
        return params.threadId === "lost-prepare" ? prepare.promise : Promise.resolve({ status: "ok", required: false });
      }
      return Promise.resolve({ status: "ok" });
    } });
    const original = runtime.dispatch("turn/start", { threadId: "lost-prepare", model: "local/shared" });
    const aborted = assert.rejects(original, { name: "AbortError" });
    await flushPortable();
    const stopParams = Object.freeze({ threadId: "lost-prepare", turnId: "keep-native" });
    const stop = runtime.dispatch("turn/interrupt", stopParams);
    assert.equal(runtime.sent[0].params, stopParams, "native stop is synchronous while prepare is unresolved");
    await stop;
    await aborted;
    for (let attempt = 0; attempt < 2; attempt++) {
      const blocked = assert.rejects(runtime.dispatch("turn/start", { threadId: "lost-prepare", model: "remote/shared" }), /摘要清理未完成.*超时/);
      await flushPortable();
      await runtime.runTimer(10_000);
      await blocked;
      assert.equal(prepares, 1, "a timeout must not approve another prepare");
    }
    assert.deepEqual(await runtime.dispatch("turn/start", { threadId: "unrelated", model: "local/shared" }), { sent: "turn/start" });
    assert.equal(runtime.portableQueueCount(), 1, "the unknown prepare remains tracked and the unrelated thread is released");
    runtime.patch.dispose();
  });

  test(`${entry} an unanswered cancel times out and a late acknowledgement can release a retry`, async () => {
    const firstCancel = portableDeferred(), retryCancel = portableDeferred();
    const calls = [];
    let prepares = 0, cancels = 0;
    const runtime = await portableStopHarness(entry, {
      portableBridge: (path, params) => {
        const action = path.split("/").at(-1);
        calls.push({ action, params });
        if (action === "prepare") return Promise.resolve({ status: "ok", required: ++prepares === 1, token: prepares === 1 ? "lost-cancel-token" : undefined });
        if (action === "cancel") return ++cancels === 1 ? firstCancel.promise : retryCancel.promise;
        return Promise.resolve({ status: "ok" });
      },
      send: async (method) => method === "thread/read" ? { thread: { status: "active" } } : { sent: method },
    });
    const failed = assert.rejects(runtime.dispatch("turn/start", { threadId: "lost-cancel", model: "local/shared" }), /任务仍在运行/);
    await flushPortable();
    await runtime.runTimer(10_000);
    await failed;
    assert.equal(runtime.portableQueueCount(), 1);
    const blocked = assert.rejects(runtime.dispatch("turn/start", { threadId: "lost-cancel", model: "remote/shared" }), /摘要清理未完成.*超时/);
    await flushPortable();
    assert.equal(cancels, 2, "the explicit send retries the token even when its original reply is missing");
    await runtime.runTimer(10_000);
    await blocked;
    assert.equal(prepares, 1);
    const edited = runtime.dispatch("turn/start", { threadId: "lost-cancel", model: "remote/shared", input: [{ text: "edited" }] });
    await flushPortable();
    firstCancel.resolve({ status: "ok" });
    assert.deepEqual(await edited, { sent: "turn/start" }, "any successful token acknowledgement confirms cleanup");
    retryCancel.reject(new Error("late cancelled bridge response"));
    await flushPortable();
    assert.deepEqual(await runtime.dispatch("turn/start", { threadId: "lost-cancel", model: "local/shared" }), { sent: "turn/start" });
    assert.ok(calls.filter((call) => call.action === "cancel").every((call) => call.params.token === "lost-cancel-token"));
    assert.equal(runtime.portableQueueCount(), 0, "late failures cannot recreate a cleaned generation");
    runtime.patch.dispose();
  });

  test(`${entry} an ordinary preflight failure retains a failed cancel for the next explicit send`, async () => {
    const retry = portableDeferred();
    let prepares = 0, cancels = 0;
    const tokens = [];
    const runtime = await portableStopHarness(entry, {
      portableBridge: async (path, params) => {
        if (path.endsWith("prepare")) return { status: "ok", required: ++prepares === 1, token: prepares === 1 ? "ordinary-failure" : undefined };
        if (path.endsWith("cancel")) {
          tokens.push(params.token);
          return ++cancels === 1 ? { status: "failed" } : retry.promise;
        }
        return { status: "ok" };
      },
      send: async (method) => method === "thread/read" ? { thread: { status: "active" } } : { sent: method },
    });
    await assert.rejects(runtime.dispatch("turn/start", { threadId: "ordinary-failure", model: "local/shared" }), /任务仍在运行/);
    assert.equal(runtime.portableQueueCount(), 1, "a task rejection cannot discard its failed token cleanup");
    const edited = runtime.dispatch("turn/start", { threadId: "ordinary-failure", model: "remote/shared" });
    await flushPortable();
    assert.equal(prepares, 1);
    assert.equal(runtime.sent.some((call) => call.method === "turn/start"), false);
    retry.resolve({ status: "ok" });
    assert.deepEqual(await edited, { sent: "turn/start" });
    assert.deepEqual(tokens, ["ordinary-failure", "ordinary-failure"]);
    assert.equal(runtime.portableQueueCount(), 0);
    runtime.patch.dispose();
  });

  for (const lateCancelFails of [false, true]) {
    test(`${entry} a preflight timeout retains late prepare cleanup after its first barrier expires (${lateCancelFails})`, async () => {
      const prepare = portableDeferred(), retry = portableDeferred();
      let prepares = 0, cancels = 0;
      const tokens = [];
      const runtime = await portableStopHarness(entry, { portableBridge: async (path, params) => {
        if (path.endsWith("prepare")) return ++prepares === 1 ? prepare.promise : { status: "ok", required: false };
        if (path.endsWith("cancel")) {
          tokens.push(params.token);
          if (++cancels === 1) return { status: lateCancelFails ? "failed" : "ok" };
          return retry.promise;
        }
        return { status: "ok" };
      } });
      const timedOut = assert.rejects(runtime.dispatch("turn/start", { threadId: "preflight-timeout", model: "local/shared" }), /生成交接摘要超时/);
      await flushPortable();
      await runtime.runTimer(180_000);
      await timedOut;
      assert.equal(runtime.portableQueueCount(), 1);
      const blocked = assert.rejects(runtime.dispatch("turn/start", { threadId: "preflight-timeout", model: "remote/shared" }), /摘要清理未完成.*超时/);
      await flushPortable();
      await runtime.runTimer(10_000);
      await blocked;
      prepare.resolve({ status: "ok", required: true, token: "timed-out-prepare" });
      await flushPortable();
      assert.equal(cancels, 1, "the original prepare observer still cleans a token after both timeouts");
      const edited = runtime.dispatch("turn/start", { threadId: "preflight-timeout", model: "remote/shared" });
      await flushPortable();
      if (lateCancelFails) {
        assert.equal(prepares, 1, "a late cancel failure is retained before the next prepare");
        assert.equal(cancels, 2);
        retry.resolve({ status: "ok" });
      }
      assert.deepEqual(await edited, { sent: "turn/start" });
      assert.equal(prepares, 2);
      assert.ok(tokens.every((token) => token === "timed-out-prepare"));
      assert.equal(runtime.portableQueueCount(), 0);
      runtime.patch.dispose();
    });
  }

  test(`${entry} an unanswered interrupt is bounded even when the bridge ignores its timeout option`, async () => {
    const interrupt = portableDeferred();
    let interrupts = 0;
    const runtime = await portableStopHarness(entry, { portableBridge: async (path) => {
      if (path.endsWith("interrupt")) return ++interrupts === 1 ? interrupt.promise : { status: "ok" };
      return { status: "ok", required: false };
    } });
    await runtime.dispatch("turn/interrupt", { threadId: "lost-interrupt", turnId: "native" });
    const blocked = assert.rejects(runtime.dispatch("turn/start", { threadId: "lost-interrupt", model: "local/shared" }), /摘要清理未完成.*超时/);
    await flushPortable();
    await runtime.runTimer(10_000);
    await blocked;
    assert.equal(runtime.sent.length, 1);
    assert.deepEqual(await runtime.dispatch("turn/start", { threadId: "lost-interrupt", model: "remote/shared" }), { sent: "turn/start" });
    interrupt.reject(new Error("late interrupt failure"));
    await flushPortable();
    assert.equal(runtime.portableQueueCount(), 0);
    runtime.patch.dispose();
  });
}

test("patch replacement preserves a disposed generation until its late token cancellation is confirmed", async () => {
  const prepare = portableDeferred();
  let prepares = 0, cancels = 0;
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], { portableBridge: async (path) => {
    if (path.endsWith("prepare")) return ++prepares === 1 ? prepare.promise : { status: "ok", required: false };
    if (path.endsWith("cancel")) return { status: ++cancels === 1 ? "failed" : "ok" };
    return { status: "ok" };
  } });
  const client = { hostId: "local" }, params = { threadId: "replaced-preflight", model: "local/shared" };
  const aborted = assert.rejects(runtime.patch.guardOutgoingRequest(client, "turn/start", params, () => assert.fail("disposed send")), { name: "AbortError" });
  await flushPortable();
  runtime.patch.version = "previous";
  const replacement = await runtime.reload();
  await aborted;
  const blocked = assert.rejects(replacement.guardOutgoingRequest(client, "turn/start", { ...params }, () => assert.fail("unconfirmed send")), /摘要清理未完成.*超时/);
  await flushPortable();
  await runtime.runTimer(10_000);
  await blocked;
  prepare.resolve({ status: "ok", required: true, token: "disposed-token" });
  await flushPortable();
  assert.equal(cancels, 1);
  assert.equal(await replacement.guardOutgoingRequest(client, "turn/start", { ...params }, () => "edited"), "edited");
  assert.equal(cancels, 2);
  assert.equal(runtime.portableQueueCount(), 0);
  replacement.dispose();
});

test("completed preflights and successfully cancelled failures release their thread states", async () => {
  let prepares = 0;
  const runtime = await portableStopHarness("direct", {
    portableBridge: async (path) => path.endsWith("prepare") ? { status: "ok", required: ++prepares === 2, token: prepares === 2 ? "cleaned" : undefined } : { status: "ok" },
    send: async (method) => method === "thread/read" ? { thread: { status: "active" } } : { sent: method },
  });
  await runtime.dispatch("turn/start", { threadId: "clean-completion", model: "local/shared" });
  await flushPortable();
  assert.equal(runtime.portableQueueCount(), 0);
  await assert.rejects(runtime.dispatch("turn/start", { threadId: "clean-failure", model: "local/shared" }), /任务仍在运行/);
  await flushPortable();
  assert.equal(runtime.portableQueueCount(), 0);
  runtime.patch.dispose();
});

test("late rejected cleanup attempts leave no unhandled promise rejections after a confirmed retry", async () => {
  const prepare = portableDeferred(), interrupt = portableDeferred(), cancellation = portableDeferred();
  const unhandled = [];
  const onUnhandled = (error) => unhandled.push(error);
  process.on("unhandledRejection", onUnhandled);
  let runtime, prepares = 0, interrupts = 0, cancels = 0;
  try {
    runtime = await portableStopHarness("direct", { portableBridge: async (path) => {
      if (path.endsWith("prepare")) return ++prepares === 1 ? prepare.promise : { status: "ok", required: false };
      if (path.endsWith("interrupt")) return ++interrupts === 1 ? interrupt.promise : { status: "ok" };
      if (path.endsWith("cancel")) return ++cancels === 1 ? cancellation.promise : { status: "ok" };
      return { status: "ok" };
    } });
    const original = assert.rejects(runtime.dispatch("turn/start", { threadId: "late-rejections", model: "local/shared" }), { name: "AbortError" });
    await flushPortable();
    await runtime.dispatch("turn/interrupt", { threadId: "late-rejections", turnId: "native" });
    await original;
    const blocked = assert.rejects(runtime.dispatch("turn/start", { threadId: "late-rejections", model: "remote/shared" }), /摘要清理未完成.*超时/);
    await flushPortable();
    await runtime.runTimer(10_000);
    await blocked;
    prepare.resolve({ status: "ok", required: true, token: "late-rejections" });
    await flushPortable();
    assert.deepEqual(await runtime.dispatch("turn/start", { threadId: "late-rejections", model: "remote/shared" }), { sent: "turn/start" });
    cancellation.reject(new Error("late cancellation rejection"));
    interrupt.reject(new Error("late interruption rejection"));
    await flushPortable();
    await flushPortable();
    assert.deepEqual(unhandled, []);
    assert.equal(runtime.portableQueueCount(), 0);
  } finally {
    process.off("unhandledRejection", onUnhandled);
    runtime?.patch.dispose();
  }
});

// Codex 26.1027 hosts the session manager in the desktop process. The composer
// calls the host RPC stub directly; the asset patch routes those sends here.
function hostedRpc({ running = false, settleAfter = 0, failCompact = false, provider = "codey_router" } = {}) {
  const calls = [];
  let compacting = false;
  let pendingPolls = settleAfter;
  return {
    calls,
    getThreadExecutionState(threadId) {
      calls.push(["state", threadId]);
      if (compacting && pendingPolls-- > 0) return Promise.resolve({ inProgress: true });
      return Promise.resolve({ inProgress: running });
    },
    sendRequest(method, params) {
      calls.push([method, params.threadId]);
      if (method === "thread/read") return Promise.resolve({ thread: { status: { type: "idle" }, modelProvider: provider } });
      if (method === "thread/compact/start") {
        if (failCompact) return Promise.reject(new Error("compact rejected"));
        compacting = true;
      }
      return Promise.resolve({});
    },
    sendFollowUpMessage(threadId, options) {
      calls.push(["sendFollowUpMessage", threadId, options.prompt]);
      return Promise.resolve("turn-1");
    },
    startTurn(threadId, options) {
      calls.push(["startTurn", threadId, options.request.input]);
      return Promise.resolve({ turn: { id: "turn-2" } });
    },
    interruptConversation(threadId, reason, expectedTurnId) {
      calls.push(["interruptConversation", threadId, reason, expectedTurnId]);
      return Promise.resolve(expectedTurnId || "turn-stopped");
    },
  };
}

function hostedPortableBridge(bridgeCalls, prepare = { status: "ok", required: true, token: "ticket" }) {
  return async (path, params) => {
    const operation = path.split("/").at(-1);
    bridgeCalls.push(operation === "prepare" ? [operation, params] : [operation]);
    if (operation === "prepare") return prepare;
    if (operation === "status") return { status: "ok", state: "completed" };
    return { status: "ok" };
  };
}

test("hosted sends summarize on the source route before the host starts the turn", async () => {
  const bridgeCalls = [];
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], { portableBridge: hostedPortableBridge(bridgeCalls) });
  runtime.setWindowValue("__codeyAppServerManagerHosted", true);
  const rpc = hostedRpc({ settleAfter: 1 });
  const sent = runtime.patch.hostedTurnCall(rpc, "sendFollowUpMessage", "hosted-thread", { prompt: "hi", model: "remote/shared" });
  await new Promise(setImmediate);
  assert.ok(!rpc.calls.some(([name]) => name === "sendFollowUpMessage"), "the host must not start the turn while compaction runs");
  await runtime.runTimers(300);
  assert.equal(await sent, "turn-1");
  assert.deepEqual(bridgeCalls, [
    ["prepare", { threadId: "hosted-thread", targetProviderId: "remote", targetModel: "shared" }],
    ["status"], ["status"], ["confirm"],
  ]);
  assert.deepEqual(rpc.calls.map(([name]) => name), [
    "thread/read", "state", "thread/read", "thread/compact/start", "state", "state", "sendFollowUpMessage",
  ]);
  runtime.patch.dispose();
});

test("hosted turn starts use the saved thread model when the composer keeps it", async () => {
  const bridgeCalls = [];
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
    portableBridge: hostedPortableBridge(bridgeCalls, { status: "ok", required: false }),
    sessionModelBridge: ({ threadId }) => ({ status: "ok", threadId, model: "local/shared", modelProvider: "codey_router" }),
  });
  runtime.setWindowValue("__codeyAppServerManagerHosted", true);
  const rpc = hostedRpc();
  const result = await runtime.patch.hostedTurnCall(rpc, "startTurn", "kept-model", { request: { threadId: "kept-model", input: ["go"] } });
  assert.deepEqual(result, { turn: { id: "turn-2" } });
  assert.deepEqual(bridgeCalls, [["prepare", { threadId: "kept-model", targetProviderId: "local", targetModel: "shared" }]]);
  assert.deepEqual(rpc.calls, [["state", "kept-model"], ["startTurn", "kept-model", ["go"]]]);
  runtime.patch.dispose();
});

test("hosted native threads never prepare a Codey handoff", async () => {
  const bridgeCalls = [];
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
    portableBridge: hostedPortableBridge(bridgeCalls),
    sessionModelBridge: ({ threadId }) => ({ status: "ok", threadId, model: "local/shared",
      modelProvider: "codey_router", indexedModelProvider: "openai" }),
  });
  runtime.setWindowValue("__codeyAppServerManagerHosted", true);
  const rpc = hostedRpc();
  assert.deepEqual(await runtime.patch.hostedTurnCall(rpc, "startTurn", "native", { request: { input: ["go"] } }),
    { turn: { id: "turn-2" } });
  const native = hostedRpc({ provider: "openai" });
  const switchRoute = () => runtime.patch.hostedTurnCall(native, "sendFollowUpMessage", "native", { model: "remote/shared" });
  await assert.rejects(switchRoute(), /创建分支/);
  await assert.rejects(switchRoute(), /创建分支/);
  assert.deepEqual(bridgeCalls, []);
  assert.deepEqual(rpc.calls.map(([name]) => name), ["state", "startTurn"]);
  assert.deepEqual(native.calls, [["thread/read", "native"]]);
  runtime.patch.dispose();
});

for (const bridgeReady of [true, false]) {
  test(`hosted selector sends require an identified provider (catalog ready: ${bridgeReady})`, async () => {
    const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
      bridgeReady, portableBridge: () => assert.fail("no handoff without a carrier"),
    });
    assert.equal(runtime.patch.snapshot().loaded, bridgeReady);
    if (!bridgeReady) runtime.connectBridge();
    runtime.setWindowValue("__codeyAppServerManagerHosted", true);
    const rpc = hostedRpc({ provider: null });
    await assert.rejects(runtime.patch.hostedTurnCall(rpc, "sendFollowUpMessage", "unknown", { model: "remote/shared" }),
      /无法确认当前对话的提供方/);
    assert.deepEqual(rpc.calls, [["thread/read", "unknown"]]);
    runtime.patch.dispose();
  });
}

test("hosted sends skip handoff for running threads, unknown targets and non-hosted pages", async () => {
  for (const scenario of ["running", "unknown-model", "not-hosted"]) {
    const bridgeCalls = [];
    const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
      portableBridge: hostedPortableBridge(bridgeCalls),
      sessionModelBridge: () => ({ status: "error" }),
    });
    if (scenario !== "not-hosted") runtime.setWindowValue("__codeyAppServerManagerHosted", true);
    const rpc = hostedRpc({ running: scenario === "running" });
    const options = { prompt: scenario, ...(scenario === "unknown-model" ? {} : { model: "remote/shared" }) };
    assert.equal(await runtime.patch.hostedTurnCall(rpc, "sendFollowUpMessage", "skip", options), "turn-1", scenario);
    // A prepared ticket would block requests of a turn that is still running.
    assert.deepEqual(bridgeCalls, [], scenario);
    assert.equal(rpc.calls.at(-1)[0], "sendFollowUpMessage", scenario);
    assert.equal(rpc.calls.some(([name]) => name === "state"), scenario !== "not-hosted", scenario);
    runtime.patch.dispose();
  }
});

test("hosted handoff failures keep the source route and never reach the host", async () => {
  const bridgeCalls = [];
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], { portableBridge: hostedPortableBridge(bridgeCalls) });
  runtime.setWindowValue("__codeyAppServerManagerHosted", true);
  const rpc = hostedRpc({ failCompact: true });
  await assert.rejects(runtime.patch.hostedTurnCall(rpc, "sendFollowUpMessage", "failed", { prompt: "hi", model: "remote/shared" }),
    /compact rejected/);
  assert.ok(!rpc.calls.some(([name]) => name === "sendFollowUpMessage"));
  assert.deepEqual(bridgeCalls.map(([name]) => name), ["prepare", "cancel"]);
  runtime.patch.dispose();
});

test("hosted interruptConversation cancels in-flight portable compaction and forwards stop arguments", async () => {
  const prepare = portableDeferred();
  const bridgeCalls = [];
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
    portableBridge: async (path, params) => {
      bridgeCalls.push([path.split("/").at(-1), params]);
      if (path.endsWith("prepare")) return prepare.promise;
      return { status: "ok" };
    },
  });
  runtime.setWindowValue("__codeyAppServerManagerHosted", true);
  const rpc = hostedRpc();
  const pendingSend = runtime.patch.hostedTurnCall(rpc, "sendFollowUpMessage", "hosted-stop", { prompt: "hi", model: "remote/shared" });
  const rejected = assert.rejects(pendingSend, { name: "AbortError" });
  await flushPortable();
  assert.equal(await runtime.patch.hostedTurnCall(rpc, "interruptConversation", "hosted-stop", "user-stop", "turn-9"), "turn-9");
  await rejected;
  assert.deepEqual(rpc.calls.at(-1), ["interruptConversation", "hosted-stop", "user-stop", "turn-9"]);
  assert.equal(bridgeCalls.some(([op, p]) => op === "interrupt" && p.threadId === "hosted-stop"), true);
  prepare.resolve({ status: "ok", required: true, token: "late-token" });
  await flushPortable();
  assert.equal(bridgeCalls.some(([op, p]) => op === "cancel" && p.token === "late-token"), true);
  runtime.patch.dispose();
});

function offlineStatsigClient({
  loadingStatus = "Ready",
  values = null,
  user = { userID: "user-1", customIDs: { stableID: "stable-1" } },
} = {}) {
  let currentValues = values;
  const writes = [];
  const memoCache = new Map();
  return {
    loadingStatus,
    _memoCache: memoCache,
    writes,
    getContext() {
      return { values: currentValues, user };
    },
    dataAdapter: {
      setData(raw) {
        writes.push(raw);
      },
    },
    updateUserSync() {
      currentValues = JSON.parse(writes.at(-1) ?? "null");
      memoCache.clear();
    },
    getDynamicConfig(name) {
      if (name !== MODEL_CONFIG_ID) return { value: {} };
      return currentValues?.dynamic_configs?.[name] ?? { value: {} };
    },
    $emt() {},
  };
}

function readNativePermissionRefresh(client) {
  const values = client.getContext().values;
  if (client.loadingStatus !== "Ready" || values == null) return null;
  return values.feature_gates?.permissionRefresh?.value ?? false;
}

test("anonymous offline Ready Statsig clients receive empty gate values once without breaking model config", async () => {
  const catalog = {
    status: "ok",
    models: ["third/model"],
    default_model: "third/model",
    model_metadata: [
      { model: "third/model", provider_id: "codey_router", route_provider_id: "third", source_model: "model" },
    ],
  };
  for (const nativeSelectionOnly of [false, true]) {
    const client = offlineStatsigClient();
    assert.equal(readNativePermissionRefresh(client), null);
    const runtime = await loadPatch(
      { ...catalog, native_selection_only: nativeSelectionOnly },
      [client, client],
      { nativeSelectionOnly },
    );
    assert.equal(client.writes.length, 1);
    const seeded = JSON.parse(client.writes[0]);
    assert.deepEqual(seeded.feature_gates, {});
    assert.equal(seeded.has_updates, true);
    assert.equal(seeded.codey_offline_statsig, true);
    assert.deepEqual(seeded.user, { userID: "user-1", customIDs: { stableID: "stable-1" } });
    assert.equal(readNativePermissionRefresh(client), false);
    runtime.dispatchDocumentEvent("click", { target: {} });
    await runtime.patch.refresh();
    assert.equal(client.writes.length, 1);
    runtime.patch.dispose();
  }
});

test("Statsig offline fork fallback skips real data or logged-in accounts and polls until Ready", async () => {
  const catalog = { status: "ok", models: ["third/model"], default_model: "third/model" };

  for (const [label, client] of [
    ["real values", offlineStatsigClient({ values: { feature_gates: { existing: { value: true } } } })],
    ["logged-in account", offlineStatsigClient({ user: { userID: "u", customIDs: { account_id: "acct-1" } }, values: null })],
  ]) {
    const runtime = await loadPatch(catalog, [client]);
    await runtime.runPendingTimers();
    assert.equal(client.writes.length, 0, label);
    await assert.rejects(() => runtime.runTimer(1500), /1500ms timer should be pending/, label);
    runtime.patch.dispose();
  }

  const delayedClient = offlineStatsigClient({ loadingStatus: "Loading", values: null });
  const delayed = await loadPatch(catalog, [delayedClient]);
  assert.equal(delayedClient.writes.length, 0);
  delayedClient.loadingStatus = "Ready";
  await delayed.runTimer(1500);
  assert.equal(delayedClient.writes.length, 1);
  assert.equal(readNativePermissionRefresh(delayedClient), false);
  await assert.rejects(() => delayed.runTimer(1500), /1500ms timer should be pending/);
  delayed.patch.dispose();

  const disposedWhileLoading = offlineStatsigClient({ loadingStatus: "Loading", values: null });
  const pending = await loadPatch(catalog, [disposedWhileLoading]);
  pending.patch.dispose();
  assert.equal(pending.timerCount(), 0);
  assert.equal(disposedWhileLoading.writes.length, 0);
});

test("Escape or drag-off pointerup cancels pending menu route intent so next turn is never ghost-hijacked", async () => {
  const catalog = {
    status: "ok",
    models: ["local/model-a", "remote/model-b"],
    default_model: "local/model-a",
    model_metadata: [
      { model: "local/model-a", source_model: "model-a", route_provider_id: "local", provider_id: "codey_router" },
      { model: "remote/model-b", source_model: "model-b", route_provider_id: "remote", provider_id: "codey_router" },
    ],
  };
  const runtime = await loadPatch(catalog, [statsigClient()]);
  const itemB = {
    dataset: { codeyRouteModel: "remote/model-b" },
    closest(selector) {
      return selector.includes("menuitem") ? itemB : null;
    },
  };
  // 按下菜单项 B 后按 Escape 取消，后续请求必须保留 local/model-a 而不被幽灵劫持到 remote/model-b。
  runtime.dispatchDocumentEvent("pointerdown", { target: itemB });
  runtime.dispatchDocumentEvent("keydown", { key: "Escape", target: {} });
  const afterEscape = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: { id: "r1", method: "turn/start", params: { threadId: "t-esc", model: "local/model-a" } },
  }).request.params;
  assert.equal(afterEscape.model, "local/model-a");
  assert.equal(afterEscape.responsesapiClientMetadata.codey_route, "local");

  // 按下菜单项 B 后拖出菜单松手，同样必须清空未确认的意图。
  runtime.dispatchDocumentEvent("pointerdown", { target: itemB });
  runtime.dispatchDocumentEvent("pointerup", { target: { closest: () => null } });
  const afterDragOff = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: { id: "r2", method: "turn/start", params: { threadId: "t-drag", model: "local/model-a" } },
  }).request.params;
  assert.equal(afterDragOff.model, "local/model-a");
  assert.equal(afterDragOff.responsesapiClientMetadata.codey_route, "local");

  // 对照：未取消的菜单点选仍正常生效，指向 remote/model-b。
  runtime.dispatchDocumentEvent("pointerdown", { target: itemB });
  const confirmed = runtime.patch.rewriteOutgoingMessage({
    type: "mcp-request",
    request: { id: "r3", method: "turn/start", params: { threadId: "t-ok", model: "local/model-a" } },
  }).request.params;
  assert.equal(confirmed.model, "remote/model-b");
  assert.equal(confirmed.responsesapiClientMetadata.codey_route, "remote");

  // 未加线路前缀的唯一第三方 sourceModel 也必须放行发送额度判断。
  assert.equal(runtime.patch.isThirdPartyModel({ hostId: "local", model: "model-a" }), true);
  runtime.patch.dispose();
});

test("hot-reloading catalog clears prewarmed threads and transparently reloads idle persisted threads on newly synced models", async () => {
  const initialCatalog = {
    status: "ok",
    models: ["local/model-a"],
    default_model: "local/model-a",
    model_metadata: [
      {
        model: "local/model-a",
        source_model: "model-a",
        route_provider_id: "local",
        provider_id: "codey_router",
        supported_reasoning_efforts: ["low", "medium", "high"],
        default_reasoning_effort: "medium",
      },
    ],
  };
  const updatedCatalog = {
    status: "ok",
    models: ["local/model-a", "local/gpt-6.3-astra"],
    default_model: "local/model-a",
    model_metadata: [
      ...initialCatalog.model_metadata,
      {
        model: "local/gpt-6.3-astra",
        source_model: "gpt-6.3-astra",
        route_provider_id: "local",
        provider_id: "codey_router",
        supported_reasoning_efforts: ["low", "medium", "high", "persistent"],
        default_reasoning_effort: "medium",
        additional_speed_tiers: ["ultrafast"],
      },
    ],
  };
  const bridgeCalls = [];
  const runtime = await loadPatch(initialCatalog, [statsigClient()], {
    portableBridge: hostedPortableBridge(bridgeCalls, { status: "ok", required: false }),
  });
  runtime.setWindowValue("__codeyAppServerManagerHosted", true);
  let prewarmCleared = 0;
  const hostClient = {
    clearPrewarmedThreads() {
      prewarmCleared += 1;
      return Promise.resolve();
    },
  };
  runtime.setWindowValue("__codeyAppServerRequestClients", new Map([["local", hostClient]]));

  assert.equal(await runtime.patch.setCatalog(updatedCatalog), true);
  assert.equal(prewarmCleared, 1, "hot-reloading a newly synced model must discard prewarmed threads");

  // 已有已落盘空闲会话切到新同步模型时，先 unsubscribe 再带 codeyRefreshModelCatalog resume。
  const rpcCalls = [];
  const makePersistedRpc = (preview = "first turn") => ({
    getThreadExecutionState(threadId) {
      rpcCalls.push(["state", threadId]);
      return Promise.resolve({ inProgress: false });
    },
    sendRequest(method, params) {
      rpcCalls.push([method, params]);
      if (method === "thread/read") {
        return Promise.resolve({
          thread: {
            id: params.threadId,
            status: { type: "idle" },
            modelProvider: "codey_router",
            preview,
            path: `/tmp/${params.threadId}.jsonl`,
            ephemeral: false,
            parentThreadId: null,
            attachedToThreadId: null,
          },
        });
      }
      return Promise.resolve({ status: "ok" });
    },
    sendFollowUpMessage(threadId, options) {
      rpcCalls.push(["sendFollowUpMessage", threadId, options.model]);
      return Promise.resolve("turn-ok");
    },
  });

  const rpc = makePersistedRpc("existing history");
  // 未变更的既有模型不触发额外 unsubscribe/resume。
  assert.equal(
    await runtime.patch.hostedTurnCall(rpc, "sendFollowUpMessage", "t-existing", {
      prompt: "stay",
      model: "local/model-a",
    }),
    "turn-ok",
  );
  assert.deepEqual(
    rpcCalls.map(([name]) => name),
    ["thread/read", "state", "sendFollowUpMessage"],
  );

  // 切到新同步的 local/gpt-6.3-astra 时，执行一次 unsubscribe + resume，后续轮次不再重复。
  rpcCalls.length = 0;
  assert.equal(
    await runtime.patch.hostedTurnCall(rpc, "sendFollowUpMessage", "t-existing", {
      prompt: "use new model",
      model: "local/gpt-6.3-astra",
    }),
    "turn-ok",
  );
  assert.deepEqual(
    rpcCalls.map(([name]) => name),
    ["state", "thread/read", "thread/unsubscribe", "thread/resume", "sendFollowUpMessage"],
  );
  assert.deepEqual(rpcCalls[3][1], {
    threadId: "t-existing",
    model: "local/gpt-6.3-astra",
    codeyRefreshModelCatalog: true,
  });

  rpcCalls.length = 0;
  assert.equal(
    await runtime.patch.hostedTurnCall(rpc, "sendFollowUpMessage", "t-existing", {
      prompt: "second turn",
      model: "local/gpt-6.3-astra",
    }),
    "turn-ok",
  );
  assert.deepEqual(
    rpcCalls.map(([name]) => name),
    ["state", "sendFollowUpMessage"],
  );

  // 尚未落盘的 0 轮次新线程（preview 为空）不能执行 unsubscribe/resume。
  rpcCalls.length = 0;
  const zeroTurnRpc = makePersistedRpc("");
  assert.equal(
    await runtime.patch.hostedTurnCall(zeroTurnRpc, "sendFollowUpMessage", "t-zero", {
      prompt: "first",
      model: "local/gpt-6.3-astra",
    }),
    "turn-ok",
  );
  assert.deepEqual(
    rpcCalls.map(([name]) => name),
    ["thread/read", "state", "thread/read", "sendFollowUpMessage"],
  );

  // 既有模型的 prefer_websockets / supports_native_web_search 或顶层 stream_max_retries 变更同样触发预热清理与空闲会话重挂。
  const wsUpdatedCatalog = {
    ...updatedCatalog,
    stream_max_retries: 5,
    runtime_supports_websockets: true,
    model_metadata: updatedCatalog.model_metadata.map((item) => (
      item.model === "local/model-a"
        ? { ...item, prefer_websockets: true, supports_native_web_search: true }
        : item
    )),
  };
  assert.equal(await runtime.patch.setCatalog(wsUpdatedCatalog), true);
  assert.equal(prewarmCleared, 2);
  rpcCalls.length = 0;
  assert.equal(
    await runtime.patch.hostedTurnCall(rpc, "sendFollowUpMessage", "t-existing", {
      prompt: "rebind after ws toggle",
      model: "local/model-a",
    }),
    "turn-ok",
  );
  assert.deepEqual(
    rpcCalls.map(([name]) => name),
    ["state", "thread/read", "thread/unsubscribe", "thread/resume", "sendFollowUpMessage"],
  );
  assert.deepEqual(rpcCalls[3][1], {
    threadId: "t-existing",
    model: "local/model-a",
    codeyRefreshModelCatalog: true,
  });

  // 仅变更顶层 stream_max_retries 也必须清理预热并重挂未改动元数据的既有模型会话。
  const retriesUpdatedCatalog = {
    ...wsUpdatedCatalog,
    stream_max_retries: 9,
  };
  assert.equal(await runtime.patch.setCatalog(retriesUpdatedCatalog), true);
  assert.equal(prewarmCleared, 3);
  rpcCalls.length = 0;
  assert.equal(
    await runtime.patch.hostedTurnCall(rpc, "sendFollowUpMessage", "t-existing", {
      prompt: "rebind after retries change",
      model: "local/gpt-6.3-astra",
    }),
    "turn-ok",
  );
  assert.deepEqual(
    rpcCalls.map(([name]) => name),
    ["state", "thread/read", "thread/unsubscribe", "thread/resume", "sendFollowUpMessage"],
  );
  assert.deepEqual(rpcCalls[3][1], {
    threadId: "t-existing",
    model: "local/gpt-6.3-astra",
    codeyRefreshModelCatalog: true,
  });

  // 仅切换线路协议导致 supports_image_detail_original 变更时，也必须清理预热并重挂受影响的模型会话。
  const imageDetailUpdatedCatalog = {
    ...retriesUpdatedCatalog,
    model_metadata: retriesUpdatedCatalog.model_metadata.map((item) => (
      item.model === "local/model-a"
        ? { ...item, supports_image_detail_original: false }
        : item
    )),
  };
  assert.equal(await runtime.patch.setCatalog(imageDetailUpdatedCatalog), true);
  assert.equal(prewarmCleared, 4);
  rpcCalls.length = 0;
  assert.equal(
    await runtime.patch.hostedTurnCall(rpc, "sendFollowUpMessage", "t-existing", {
      prompt: "rebind after protocol change",
      model: "local/model-a",
    }),
    "turn-ok",
  );
  assert.deepEqual(
    rpcCalls.map(([name]) => name),
    ["state", "thread/read", "thread/unsubscribe", "thread/resume", "sendFollowUpMessage"],
  );
  assert.deepEqual(rpcCalls[3][1], {
    threadId: "t-existing",
    model: "local/model-a",
    codeyRefreshModelCatalog: true,
  });

  runtime.patch.dispose();
});

test("cancelling a turn while hot-reload unsubscribes still recovers the thread with thread/resume", async () => {
  const initialCatalog = {
    status: "ok",
    models: ["local/model-a"],
    default_model: "local/model-a",
    model_metadata: [
      {
        model: "local/model-a",
        source_model: "model-a",
        route_provider_id: "local",
        provider_id: "codey_router",
        prefer_websockets: false,
      },
    ],
  };
  const updatedCatalog = {
    ...initialCatalog,
    model_metadata: [
      { ...initialCatalog.model_metadata[0], prefer_websockets: true },
    ],
  };
  const bridgeCalls = [];
  const runtime = await loadPatch(initialCatalog, [statsigClient()], {
    portableBridge: hostedPortableBridge(bridgeCalls, { status: "ok", required: false }),
  });
  runtime.setWindowValue("__codeyAppServerManagerHosted", true);
  assert.equal(await runtime.patch.setCatalog(updatedCatalog), true);

  let resolveUnsubscribe;
  const rpcCalls = [];
  const rpc = {
    getThreadExecutionState() {
      return Promise.resolve({ inProgress: false });
    },
    sendRequest(method, params) {
      rpcCalls.push([method, params]);
      if (method === "thread/read") {
        return Promise.resolve({
          thread: {
            id: params.threadId,
            status: { type: "idle" },
            modelProvider: "codey_router",
            preview: "existing turn",
            path: `/tmp/${params.threadId}.jsonl`,
          },
        });
      }
      if (method === "thread/unsubscribe") {
        return new Promise((resolve) => {
          resolveUnsubscribe = () => resolve({ status: "ok" });
        });
      }
      return Promise.resolve({ status: "ok" });
    },
    sendFollowUpMessage() {
      rpcCalls.push(["sendFollowUpMessage"]);
      return Promise.resolve("turn-ok");
    },
    interruptConversation() {
      return Promise.resolve();
    },
  };

  const pendingTurn = runtime.patch.hostedTurnCall(rpc, "sendFollowUpMessage", "t-cancel", {
    prompt: "cancel during unsubscribe",
    model: "local/model-a",
  });
  for (let i = 0; i < 10 && !resolveUnsubscribe; i += 1) {
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
  assert.ok(resolveUnsubscribe, "expected thread/unsubscribe to be in flight");

  await runtime.patch.hostedTurnCall(rpc, "interruptConversation", "t-cancel");
  await assert.rejects(pendingTurn, /发送已取消/);

  resolveUnsubscribe();
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.ok(
    rpcCalls.some(([method, params]) => (
      method === "thread/resume"
      && params?.threadId === "t-cancel"
      && params?.codeyRefreshModelCatalog === true
    )),
    `expected fallback thread/resume after cancelled unsubscribe, got: ${JSON.stringify(rpcCalls)}`,
  );
  assert.equal(rpcCalls.some(([method]) => method === "sendFollowUpMessage"), false);
  runtime.patch.dispose();
});
