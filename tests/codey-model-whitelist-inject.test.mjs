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

test("manual compaction cannot leak unsupported minimal effort to a local fork (#69084)", async () => {
  const { patch } = await loadPatch({
    status: "ok", models: ["route/astra", "route/other"], default_model: "route/astra",
    model_metadata: [
      { model: "route/astra", supported_reasoning_efforts: ["low", "medium", "high"], default_reasoning_effort: "medium" },
      { model: "route/other", supported_reasoning_efforts: ["minimal", "high"] },
    ],
  }, [statsigClient()]);
  let saved = { model: "route/astra", effort: "high" };
  let calls = 0, disposed = 0, released = 0;
  const rpc = {
    getConversationActionSettings(id) {
      assert.equal(id, "parent");
      calls++;
      const request = Promise.resolve({ latestThreadSettings: saved, [Symbol.dispose]() { released++; } });
      request[Symbol.dispose] = () => { disposed++; };
      return request;
    },
  };
  const fork = (latestModel, latestReasoningEffort, host = "local") =>
    patch.hostedForkEffort(rpc, host, "parent", { latestModel, latestReasoningEffort });
  assert.equal(await fork("route/astra", "minimal", "remote"), "minimal");
  assert.equal(await fork("route/astra", "low"), "low");
  assert.equal(await fork("route/other", "minimal"), "minimal");
  assert.equal(calls, 0);
  assert.equal(await fork("route/astra", "minimal"), "high");
  saved = { model: "different/astra", effort: "high" };
  assert.equal(await fork("route/astra", "minimal"), "medium");
  saved = { model: "route/astra", effort: "minimal" };
  assert.equal(await fork("route/astra", "minimal"), "medium");
  saved = { model: "unlisted", effort: "high" };
  assert.equal(await fork("unlisted", "minimal"), "high");
  assert.equal(await fork("other", "minimal"), "minimal");
  assert.equal(disposed, calls);
  assert.equal(released, calls);
  rpc.getConversationActionSettings = async () => { throw new Error("host disconnected"); };
  assert.equal(await fork("route/astra", "minimal"), "medium");
  assert.equal(await fork("unlisted", "minimal"), "minimal");
  patch.dispose();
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
  assert.equal(storageAccesses, 0, "native selection does not touch legacy route localStorage");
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

  assert.equal(patch.version, "90");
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

const hostedTargetFor = (params) => {
  const model = typeof params?.model === "string" ? params.model : "";
  const sep = model.indexOf("/");
  if (sep <= 0 || !params?.threadId) return null;
  return { target: { threadId: params.threadId, targetProviderId: model.slice(0, sep), targetModel: model.slice(sep + 1) } };
};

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
  const params = { threadId: "portable", model: "remote/shared" };
  const result = runtime.patch.guardOutgoingRequest(client, "turn/start", params,
    () => { calls.push("target"); return "sent"; }, async (method) => {
      calls.push(method);
      if (method === "thread/read") return { thread: { status: { type: "idle" } } };
      notify("item/completed", "old");
      notify("item/started", "current");
      notify("item/completed", "current");
      return {};
    }, hostedTargetFor(params));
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
    const body = new FakeElementCore("body");
    const calls = [];
    const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
      documentBody: body,
      portableBridge: async (path) => { calls.push(path); return response; },
    });
    try {
      const params = { threadId: "failed-prepare", model: "remote/shared" };
      await assert.rejects(runtime.patch.guardOutgoingRequest({ hostId: "local" }, "turn/start",
        params,
        () => assert.fail("must not dispatch the turn"),
        () => assert.fail("must not read or compact the thread"),
        hostedTargetFor(params)), { message: expected });
      assert.deepEqual(calls, ["/session/portable-compaction/prepare"], "a response without a token must not be cancelled");
      const notice = body.children.find((child) => child.id === "codey-provider-mismatch-notice");
      assert.equal(notice?.getAttribute("role"), "alert");
      assert.equal(notice?.textContent, expected);
    } finally {
      runtime.patch.dispose();
    }
  }
});

test("portable guard blocks busy threads and retains source selection", async () => {
  const calls = [];
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
    portableBridge: async (path) => { calls.push(path); return { status: "ok", required: true, token: "busy" }; },
  });
  const params = { threadId: "busy", model: "remote/shared" };
  await assert.rejects(runtime.patch.guardOutgoingRequest({ hostId: "local" }, "turn/start", params,
    () => assert.fail("must not send target"), async () => ({ thread: { status: { type: "active" } } }),
    hostedTargetFor(params)), /任务仍在运行/);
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
  const firstParams = { threadId: "serial", model: "remote/shared" };
  const secondParams = { threadId: "serial", model: "local/shared" };
  const first = runtime.patch.guardOutgoingRequest(client, "turn/start", firstParams, () => assert.fail("disposed"), undefined, hostedTargetFor(firstParams));
  const second = runtime.patch.guardOutgoingRequest(client, "turn/start", secondParams, () => assert.fail("disposed"), undefined, hostedTargetFor(secondParams));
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
    const params = { threadId: "test", model: "remote/shared" };
    const pending = runtime.patch.guardOutgoingRequest({ hostId: "local" }, "turn/start", params,
      () => { calls.push("target"); return true; }, async (method) => {
        calls.push(method);
        return { thread: { status: { type: "idle" } } };
      }, hostedTargetFor(params));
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
      method === "turn/start" && !options.nativeSelectionOnly ? hostedTargetFor(params) : null,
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
  const nextParams = { threadId: "reentry-stop", model: "remote/shared" };
  await runtime.patch.guardOutgoingRequest(client, "turn/start", originalParams, () => {
    assert.equal(runtime.patch.guardOutgoingRequest(client, "turn/start", originalParams, () => assert.fail("reentry should bypass"), undefined, hostedTargetFor(originalParams)), null);
    assert.equal(runtime.patch.guardOutgoingRequest(client, "turn/interrupt", { threadId: "reentry-stop", turnId: "native" }), null);
    newer = runtime.patch.guardOutgoingRequest(client, "turn/start", nextParams, () => "new", undefined, hostedTargetFor(nextParams));
    assert.ok(newer instanceof Promise, "a different request during reentry still goes through the queue");
  }, undefined, hostedTargetFor(originalParams));
  await flushPortable();
  assert.equal(prepares, 1);
  const repeated = runtime.patch.guardOutgoingRequest(client, "turn/start", originalParams, () => "repeated", undefined, hostedTargetFor(originalParams));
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
  const aborted = assert.rejects(runtime.patch.guardOutgoingRequest(client, "turn/start", params, () => assert.fail("disposed send"), undefined, hostedTargetFor(params)), { name: "AbortError" });
  await flushPortable();
  runtime.patch.version = "previous";
  const replacement = await runtime.reload();
  await aborted;
  const blocked = assert.rejects(replacement.guardOutgoingRequest(client, "turn/start", { ...params }, () => assert.fail("unconfirmed send"), undefined, hostedTargetFor(params)), /摘要清理未完成.*超时/);
  await flushPortable();
  await runtime.runTimer(10_000);
  await blocked;
  prepare.resolve({ status: "ok", required: true, token: "disposed-token" });
  await flushPortable();
  assert.equal(cancels, 1);
  assert.equal(await replacement.guardOutgoingRequest(client, "turn/start", { ...params }, () => "edited", undefined, hostedTargetFor(params)), "edited");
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

test("hosted OpenAI threads restore the official route and honor a subsequent manual switch", async () => {
  const bridgeCalls = [];
  let savedModel = "shared";
  const official = ["codey-official-account-default", "codey-official-account-other"].map((id) => ({
    model: `${id}/shared`, source_model: "shared", route_provider_id: id,
    provider_id: "codey_router", official_account: true,
  }));
  const runtime = await loadPatch({
    ...mixedCompactionCatalog,
    models: [...mixedCompactionCatalog.models, ...official.map(({ model }) => model)],
    model_metadata: [...mixedCompactionCatalog.model_metadata, ...official],
  }, [statsigClient()], {
    portableBridge: hostedPortableBridge(bridgeCalls, { status: "ok", required: false }),
    sessionModelBridge: ({ threadId }) => ({ status: "ok", threadId, model: savedModel,
      modelProvider: "openai", indexedModelProvider: "openai", nativeRouteProviderId: "codey-official-account-other" }),
  });
  runtime.setWindowValue("__codeyAppServerManagerHosted", true);
  const rpc = hostedRpc({ provider: "openai" });
  await runtime.patch.hostedTurnCall(rpc, "startTurn", "native", { request: { input: ["go"] } });
  savedModel = "gpt-6-astra";
  await runtime.patch.hostedTurnCall(rpc, "startTurn", "native", {
    request: { model: "shared", input: ["again"] },
  });
  assert.equal(await runtime.patch.hostedTurnCall(rpc, "sendFollowUpMessage", "native", {
    model: "remote/shared", prompt: "continue",
  }), "turn-1");
  assert.deepEqual(bridgeCalls, [
    ["prepare", { threadId: "native", targetProviderId: "codey-official-account-other", targetModel: "shared" }],
    ["prepare", { threadId: "native", targetProviderId: "codey-official-account-other", targetModel: "shared" }],
    ["prepare", { threadId: "native", targetProviderId: "remote", targetModel: "shared" }],
  ]);
  assert.deepEqual(rpc.calls.at(-1), ["sendFollowUpMessage", "native", "continue"]);
  runtime.patch.dispose();
});

test("hosted threads on unrelated custom providers never prepare a Codey handoff", async () => {
  const bridgeCalls = [];
  const runtime = await loadPatch(mixedCompactionCatalog, [statsigClient()], {
    portableBridge: hostedPortableBridge(bridgeCalls),
    sessionModelBridge: ({ threadId }) => ({ status: "ok", threadId, model: "local/shared",
      modelProvider: "codey_router", indexedModelProvider: "custom-provider" }),
  });
  runtime.setWindowValue("__codeyAppServerManagerHosted", true);
  const rpc = hostedRpc();
  assert.deepEqual(await runtime.patch.hostedTurnCall(rpc, "startTurn", "native", { request: { input: ["go"] } }),
    { turn: { id: "turn-2" } });
  const native = hostedRpc({ provider: "custom-provider" });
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
  const makePersistedRpc = (preview = "first turn", provider = "codey_router") => ({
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
            modelProvider: provider,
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

  const nativeRpc = makePersistedRpc("original history", "openai");
  await runtime.patch.hostedTurnCall(nativeRpc, "sendFollowUpMessage", "t-native", {
    prompt: "switch", model: "local/gpt-6.3-astra",
  });
  assert.deepEqual(rpcCalls.find(([method]) => method === "thread/resume"), ["thread/resume", {
    threadId: "t-native", model: "local/gpt-6.3-astra", codeyRefreshModelCatalog: true,
  }]);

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

test("hot-reload disposes clearPrewarmedThreads handles, reloads follow-ups without options.model across bare/alias/#2 routes, and distinguishes pre-reload 0-turn drafts from post-reload threads", async () => {
  const initialCatalog = {
    status: "ok",
    models: ["gpt-5.4", "local/model-a", "openai#2/gpt-5.4"],
    default_model: "gpt-5.4",
    stream_max_retries: 2,
    model_metadata: [
      { model: "gpt-5.4", source_model: "gpt-5.4", route_provider_id: "openai", provider_id: "codey_router" },
      { model: "local/model-a", source_model: "model-a", route_provider_id: "local", provider_id: "codey_router" },
      { model: "openai#2/gpt-5.4", source_model: "gpt-5.4", route_provider_id: "openai#2", provider_id: "codey_router" },
    ],
  };
  const updatedCatalog = { ...initialCatalog, stream_max_retries: 6 };
  const savedByThread = new Map([
    ["t-official", "gpt-5.4"],
    ["t-alias", "local/model-a"],
    ["t-hash2", "openai#2/gpt-5.4"],
    ["t-draft", "local/model-a"],
    ["t-post-reload", "local/model-a"],
  ]);
  const bridgeCalls = [];
  const runtime = await loadPatch(initialCatalog, [statsigClient()], {
    portableBridge: hostedPortableBridge(bridgeCalls, { status: "ok", required: false }),
    sessionModelBridge: ({ threadId }) => ({
      status: "ok",
      threadId,
      model: savedByThread.get(threadId),
      modelProvider: "codey_router",
    }),
  });
  runtime.setWindowValue("__codeyAppServerManagerHosted", true);
  let clearPrewarmedDisposed = 0;
  let remoteClears = 0;
  runtime.setWindowValue("__codeyAppServerRequestClients", new Map([
    ["remote", { clearPrewarmedThreads() { remoteClears++; } }],
    ["local", {
      clearPrewarmedThreads() {
        const pending = Promise.resolve();
        pending[Symbol.dispose] = () => { clearPrewarmedDisposed += 1; };
        return pending;
      },
    }],
  ]));

  const beforeReloadSec = Math.floor(Date.now() / 1000) - 60;
  assert.equal(await runtime.patch.setCatalog(updatedCatalog), true);
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.equal(clearPrewarmedDisposed, 1, "clearPrewarmedThreads RpcPromise handle must be disposed");
  assert.equal(remoteClears, 0, "a local catalog update must not discard a remote host's threads");

  const afterReloadSec = Math.floor(Date.now() / 1000) + 60;
  const threadFixtures = new Map([
    ["t-official", { preview: "existing", createdAt: beforeReloadSec }],
    ["t-alias", { preview: "existing", createdAt: beforeReloadSec }],
    ["t-hash2", { preview: "existing", createdAt: beforeReloadSec }],
    ["t-draft", { preview: "", createdAt: beforeReloadSec }],
    ["t-post-reload", { preview: "fresh", createdAt: afterReloadSec }],
  ]);
  const rpcCalls = [];
  const rpc = {
    getThreadExecutionState: () => Promise.resolve({ inProgress: false }),
    sendRequest(method, params) {
      rpcCalls.push([method, params]);
      if (method === "thread/read") {
        const fixture = threadFixtures.get(params.threadId) || { preview: "existing", createdAt: beforeReloadSec };
        return Promise.resolve({
          thread: {
            id: params.threadId,
            status: { type: "idle" },
            modelProvider: "codey_router",
            preview: fixture.preview,
            createdAt: fixture.createdAt,
            path: `/tmp/${params.threadId}.jsonl`,
          },
        });
      }
      return Promise.resolve({ status: "ok" });
    },
    sendFollowUpMessage() {
      rpcCalls.push(["sendFollowUpMessage"]);
      return Promise.resolve("turn-ok");
    },
  };

  // Follow-up turns without options.model must still reload catalog using the resolved selector model.
  for (const [threadId, expectedModel] of [
    ["t-official", "gpt-5.4"],
    ["t-alias", "local/model-a"],
    ["t-hash2", "openai#2/gpt-5.4"],
  ]) {
    rpcCalls.length = 0;
    assert.equal(
      await runtime.patch.hostedTurnCall(rpc, "sendFollowUpMessage", threadId, { prompt: "follow up" }),
      "turn-ok",
      threadId,
    );
    const resume = rpcCalls.find(([method]) => method === "thread/resume");
    assert.ok(resume, `${threadId} must call thread/resume after hot reload`);
    assert.deepEqual(resume[1], {
      threadId,
      model: expectedModel,
      codeyRefreshModelCatalog: true,
    });
  }

  // Pre-hot-reload 0-turn draft skips reload on Turn 1 (empty preview), then reloads on Turn 2 once persisted.
  rpcCalls.length = 0;
  await runtime.patch.hostedTurnCall(rpc, "sendFollowUpMessage", "t-draft", { prompt: "turn 1" });
  assert.equal(rpcCalls.some(([method]) => method === "thread/resume"), false, "0-turn draft must not resume before rollout exists");

  threadFixtures.set("t-draft", { preview: "turn 1", createdAt: beforeReloadSec });
  rpcCalls.length = 0;
  await runtime.patch.hostedTurnCall(rpc, "sendFollowUpMessage", "t-draft", { prompt: "turn 2" });
  assert.equal(rpcCalls.some(([method]) => method === "thread/resume"), true, "pre-reload draft must reload on Turn 2");

  // Post-hot-reload thread (createdAt > lastHotReloadAtSec) skips redundant unsubscribe/resume.
  rpcCalls.length = 0;
  await runtime.patch.hostedTurnCall(rpc, "sendFollowUpMessage", "t-post-reload", { prompt: "turn 2" });
  assert.equal(rpcCalls.some(([method]) => method === "thread/resume"), false, "post-reload thread must not trigger redundant reload");

  runtime.patch.dispose();
});

if (process.env.CODEY_CATALOG_BENCH) {
  test("model catalog scale benchmark", async () => {
    for (const size of [50, 1000, 10000]) {
      const models = Array.from({ length: size }, (_, i) => "route/Model-" + i);
      const input = {
        status: "ok",
        models,
        default_model: models.at(-1).toUpperCase(),
        model_metadata: models.map((name, i) => ({
          model: name.toUpperCase(),
          display_name: "Custom " + i,
          provider_id: "codey_router",
          route_provider_id: "route",
          source_model: "Model-" + i,
        })).reverse(),
      };
      const samples = [];
      for (let i = 0; i < 11; ++i) {
        const { patch } = await loadPatch({ status: "ok", models: [] }, [statsigClient()]);
        const start = performance.now();
        await patch.setCatalog(input);
        samples.push(performance.now() - start);
        assert.deepEqual(patch.snapshot(), { loaded: true, models, defaultModel: models.at(-1) });
        assert.equal(patch.presentModel(models.at(-1)).displayName, "Custom " + (size - 1));
        patch.dispose();
      }
      const first = samples.shift();
      samples.sort((a, b) => a - b);
      console.log({ size, first, p50: samples[4], p95: samples[9] });
    }
  });
}
