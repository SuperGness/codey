import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { flushMicrotasks } from "./helpers/flush.mjs";
import { TextEncoder } from "node:util";
import vm from "node:vm";

import { FakeElementCore } from "./helpers/fake-element.mjs";

const source = readFileSync(new URL("../public/codey-inject.js", import.meta.url), "utf8");

class FakeElement extends FakeElementCore {
  constructor(attributes = {}) {
    super("div", { attributes });
    this.removed = false;
    this.querySelectorAllCalls = [];
    const classes = new Set();
    this.classList = {
      add: (className) => classes.add(className),
      contains: (className) => classes.has(className),
      remove: (className) => classes.delete(className),
      toggle: (className) => (
        classes.has(className) ? (classes.delete(className), false) : (classes.add(className), true)
      ),
    };
  }

  querySelector(selector) {
    if (selector === "[data-local-conversation-final-assistant]") return {};
    return super.querySelector(selector);
  }

  querySelectorAll(selector) {
    this.querySelectorAllCalls.push(selector);
    if (this.getAttribute("data-terminal-error") === "true") {
      return [new FakeElement({ "data-status": "failed" })];
    }
    return [];
  }

  matches(selector) {
    const selectors = String(selector).split(",").map((candidate) => candidate.trim());
    return selectors.some((candidate) => (
      candidate === "[data-turn-key]" && this.hasAttribute("data-turn-key")
    ) || (
      candidate === "[data-above-composer-conversation-id]" && this.hasAttribute("data-above-composer-conversation-id")
    ) || (
      candidate === "[data-app-action-sidebar-thread-row]" && this.hasAttribute("data-app-action-sidebar-thread-row")
    ) || (
      candidate === '[data-message-author-role="user"]' && this.getAttribute("data-message-author-role") === "user"
    ));
  }

  closest() {
    return null;
  }

  getClientRects() {
    return this.layoutHidden ? [] : [1];
  }

  appendChild() {}

  remove() {
    this.removed = true;
  }
}

class TreeElement extends FakeElement {
  querySelectorAll(selector) {
    this.querySelectorAllCalls.push(selector);
    return FakeElementCore.prototype.querySelectorAll.call(this, selector);
  }

  closest(selector) {
    return FakeElementCore.prototype.closest.call(this, selector);
  }

  appendChild(child) {
    if (child.parentElement) {
      const siblings = child.parentElement.children;
      const index = siblings.indexOf(child);
      if (index >= 0) siblings.splice(index, 1);
    }
    child.parentElement = this;
    child.isConnected = this.isConnected;
    child.removed = false;
    this.children.push(child);
    return child;
  }
}

function attachReactTurn(row, {
  items = [],
  status = "completed",
  turnId = row.getAttribute("data-turn-key"),
} = {}) {
  row.__reactProps$test = {
    children: {
      props: {
        entry: {
          turnId,
          turnKey: turnId,
          turn: { items, status },
        },
      },
    },
  };
  return row;
}

const messageSelectButton = (row) => row.children.find(
  (child) => child.dataset.codeyMessageSelect === "true",
) || null;

function loadInjection({
  initialNow = 1_000_000,
  initialSessionId = "session-1",
  turnIds = ["turn-1"],
  sessionTitle = "排查飞书通知",
  bridgeHandler = null,
  codexSessionController = null,
  codexSignalDispatcher = null,
  discoveredAppServerManager = null,
  localAppServerManager = null,
  appServerManagers = new Map(),
  selectedTurnIds = [],
  hiddenTurnIds = [],
  sessionElements = {},
} = {}) {
  const rows = turnIds.map((turnId) => new FakeElement({ "data-turn-key": turnId }));
  rows.forEach((row) => {
    row.layoutHidden = hiddenTurnIds.includes(row.getAttribute("data-turn-key"));
    row.dataset.codeyMessageId = row.getAttribute("data-turn-key");
    if (selectedTurnIds.includes(row.dataset.codeyMessageId)) {
      row.classList.add("codey-message-selected");
    }
  });
  const sidebarThread = new FakeElement({
    "data-app-action-sidebar-thread-id": "local:session-1",
    "data-app-action-sidebar-thread-title": sessionTitle,
  });
  let now = initialNow;
  let sessionId = initialSessionId;
  const bridgeCalls = [];
  const alerts = [];
  const confirmations = [];
  let reloadCount = 0;
  const timers = [];
  const toolbar = new FakeElement();
  const placeholder = new FakeElement();
  const documentElement = new FakeElement();
  const documentBody = new FakeElement();
  const managerAssetUrl = "app://-/assets/app-initial-completion-reconcile.js";
  let managerModule = null;
  if (discoveredAppServerManager || localAppServerManager) {
    const scope = {
      query: null,
      get(_key, hostId) { return hostId === "local" ? localAppServerManager : null; },
      set() {},
      watch() {},
      when() {},
      forHost() {},
    };
    documentBody.__reactFiber$test = {
      dependencies: null,
      memoizedProps: null,
      memoizedState: { scope },
      return: null,
      updateQueue: null,
    };
    function resolveManager(candidateScope, hostId) {
      candidateScope.get();
      candidateScope.forHost();
      if (hostId !== "local") throw new Error("AppServerManager RPC is not connected");
      return discoveredAppServerManager;
    }
    managerModule = { resolveManager };
    if (localAppServerManager) {
      managerModule.LocalRegistry = class {
        constructor() { throw new Error("registry constructors must not run during discovery"); }
        getAll() { return this.scope.get("managers"); }
        getForHostId(hostId) { return this.scope.get("manager", hostId); }
      };
    }
  }
  const document = {
    documentElement,
    body: documentBody,
    scripts: managerModule ? [{ src: managerAssetUrl }] : [],
    visibilityState: "visible",
    getElementById(id) {
      if (id === "codey-injected-style" || id === "codey-settings-button") return placeholder;
      if (id === "codey-message-toolbar") return toolbar;
      return null;
    },
    querySelector(selector) {
      if (selector in sessionElements) return sessionElements[selector][0] || null;
      if (selector === "[data-above-composer-conversation-id]" && sessionId) {
        return new FakeElement({ "data-above-composer-conversation-id": sessionId });
      }
      return null;
    },
    querySelectorAll(selector) {
      if (selector in sessionElements) return sessionElements[selector];
      if (selector === "[data-turn-key]") {
        return rows.filter((row) => !row.removed && row.hasAttribute("data-turn-key"));
      }
      if (selector === "[data-codey-message-id]") {
        return rows.filter((row) => !row.removed && row.dataset.codeyMessageId);
      }
      if (selector === ".codey-message-selected[data-codey-message-id]") {
        return rows.filter((row) => (
          !row.removed
          && row.dataset.codeyMessageId
          && row.classList.contains("codey-message-selected")
        ));
      }
      if (selector === "[data-app-action-sidebar-thread-id][data-app-action-sidebar-thread-title]") {
        return [sidebarThread];
      }
      return [];
    },
    createElement() {
      return new FakeElement();
    },
  };
  let mutationHandler = null;
  const window = {
    __codeyAppServerManagers: appServerManagers,
    __codexSessionDeleteBridge: async (path, payload, options = {}) => {
      bridgeCalls.push({ options, path, payload });
      if (bridgeHandler) return bridgeHandler(path, payload, options);
      return { status: "ok" };
    },
    __codeyCodexSessionController: codexSessionController,
    __codeyCodexSignalDispatcher: codexSignalDispatcher,
    addEventListener: () => {},
    alert: (message) => alerts.push(String(message)),
    clearTimeout: () => {},
    confirm: (message) => {
      confirmations.push(String(message));
      return true;
    },
    dispatchEvent: () => true,
    getComputedStyle: () => ({ display: "block", visibility: "visible" }),
    requestIdleCallback: (callback) => {
      callback({ didTimeout: false, timeRemaining: () => 50 });
      return 1;
    },
    setTimeout: (callback) => {
      timers.push(callback);
      return timers.length;
    },
    localStorage: {
      length: 0,
      key: () => null,
      getItem: () => null,
      setItem: () => {},
    },
  };
  if (managerModule) {
    window.__codeyImportCodexAsset = async (url) => {
      assert.equal(url, managerAssetUrl);
      return managerModule;
    };
  }
  const renderDeletion = (targetSessionId, messageIds) => {
    if (targetSessionId !== window.__codeyGetSessionId()) return;
    for (const row of rows) {
      if (!row.layoutHidden && messageIds.includes(window.__codeyGetMessageId(row))) row.remove();
    }
  };
  const controller = window.__codeyCodexSessionController;
  if (typeof controller?.finishMessageDeletion === "function") {
    const finish = controller.finishMessageDeletion;
    controller.finishMessageDeletion = async (targetSessionId, messageIds) => {
      const result = await finish(targetSessionId, messageIds);
      renderDeletion(targetSessionId, messageIds);
      return result;
    };
  }
  window.window = window;
  const MutationObserver = class {
    constructor(handler) {
      mutationHandler = handler;
    }

    observe() {}
  };
  class ControlledDate extends Date {
    constructor(...args) {
      super(...(args.length ? args : [now]));
    }

    static now() {
      return now;
    }
  }
  const context = vm.createContext({
    __codeyAppServerManagers: appServerManagers,
    Map,
    atob: (value) => Buffer.from(value, "base64").toString("binary"),
    btoa: (value) => Buffer.from(value, "binary").toString("base64"),
    console,
    CustomEvent: class {
      constructor(type, options = {}) {
        this.type = type;
        this.detail = options.detail;
      }
    },
    Date: ControlledDate,
    document,
    HTMLElement: FakeElement,
    location: {
      pathname: "/",
      search: "",
      reload: () => {
        reloadCount += 1;
      },
    },
    MutationObserver,
    performance: { now: () => now },
    TextEncoder,
    URL,
    URLSearchParams,
    window,
  });
  const disposeSymbol = vm.runInContext("Symbol.dispose", context);
  vm.runInContext(source, context);
  rows.forEach((row) => {
    row.dataset.codeyMessageId = window.__codeyGetMessageId(row);
  });
  return {
    advanceTime: (milliseconds) => {
      now += milliseconds;
    },
    appendTurn: (turnId) => {
      const row = new FakeElement({ "data-turn-key": turnId });
      rows.push(row);
      return row;
    },
    appendExistingRow: (row) => {
      rows.push(row);
      return row;
    },
    alerts,
    bridgeCalls,
    confirmations,
    disposeSymbol,
    document,
    emitMutations: (mutations) => mutationHandler?.(mutations),
    flushTimers: () => {
      while (timers.length) timers.shift()();
    },
    getReloadCount: () => reloadCount,
    removeTurnRows: () => rows.splice(0),
    getTurnRow: (index = 0) => rows[index] || null,
    getVisibleTurnIds: () => rows
      .filter((row) => !row.removed)
      .map((row) => row.getAttribute("data-turn-key")),
    setSessionId: (value) => {
      sessionId = String(value);
    },
    setTurnText: (index, value) => {
      const row = rows[index];
      if (row) row.textContent = String(value);
    },
    toolbar,
    window,
  };
}

const createLocalDeletionManager = (overrides = {}) => ({
  getHostId() { return "local"; },
  getConversation() { return { turns: [], resumeState: "resumed" }; },
  getStreamRole() { return { role: "owner" }; },
  async sendRequest() {},
  updateConversationState() {},
  inactiveThreadUnsubscriber: { clearConversationStreamOwnership() {} },
  ...overrides,
});

const createRecoveryController = (events, overrides = {}) => ({
  kind: "manager",
  async prepareMessageDeletion() {},
  async finishMessageDeletion() {},
  async refreshRecentConversations() {},
  async reconcileCompletedConversation(payload) {
    events.push({ payload, type: "reconcile" });
    return true;
  },
  ...overrides,
});

test("reconciles the current session through AppServerManager without a completion bridge", async () => {
  const events = [];
  const runtime = loadInjection({
    codexSessionController: createRecoveryController(events),
  });

  await flushMicrotasks();

  assert.deepEqual(JSON.parse(JSON.stringify(events)), [{
    payload: {
      collaborationMode: null,
      conversationId: "session-1",
      model: null,
      reasoningEffort: null,
      serviceTier: null,
      showThreadGoalResumeConfirmation: false,
      workspaceRoots: [],
    },
    type: "reconcile",
  }]);
  assert.equal(
    runtime.bridgeCalls.some((call) => call.path === "/session/completion-state"),
    false,
  );
  assert.equal(await runtime.window.__codeyReconcileStaleCompletedTask(), false);
  assert.equal(events.length, 1);
});

test("uses the visible retained session for initial reconciliation", async () => {
  const events = [];
  const hidden = new FakeElement({
    "data-above-composer-conversation-id": "session-hidden",
  });
  hidden.layoutHidden = true;
  const visible = new FakeElement({
    "data-above-composer-conversation-id": "session-visible",
  });
  const selector = "[data-above-composer-conversation-id]";
  loadInjection({
    codexSessionController: createRecoveryController(events),
    sessionElements: {
      [selector]: [hidden, visible],
    },
  });

  await flushMicrotasks();

  assert.deepEqual(
    events.map((event) => event.payload.conversationId),
    ["session-visible"],
  );
});

test("reconciles when the conversation appears after renderer startup", async () => {
  const events = [];
  const runtime = loadInjection({
    initialSessionId: "",
    codexSessionController: createRecoveryController(events),
  });

  await flushMicrotasks();
  assert.equal(events.length, 0);

  runtime.setSessionId("session-1");
  const mutation = {
    type: "childList",
    target: new FakeElement(),
    addedNodes: [],
    removedNodes: [],
  };
  // The session lookup reads layout, so mutation batches defer it to a timer.
  runtime.emitMutations([mutation]);
  runtime.emitMutations([mutation]);
  await flushMicrotasks();
  assert.equal(events.length, 0);

  runtime.flushTimers();
  await flushMicrotasks();

  assert.deepEqual(events.map((event) => event.payload.conversationId), ["session-1"]);
});



test("React manager discovery enumerates an object shared by many fibers once per scan", () => {
  const runtime = loadInjection({ initialSessionId: "" });
  let enumerations = 0;
  const shared = new Proxy(Object.fromEntries(Array.from({ length: 2_000 }, (_, index) => [`k${index}`, index])), {
    ownKeys(target) {
      enumerations += 1;
      return Reflect.ownKeys(target);
    },
  });
  const manager = { sendRequest() { throw Error("must not send"); } };
  const scope = { query: null, get() {}, set() {}, watch() {}, when() {} };
  let fiber = { memoizedState: { scope }, memoizedProps: { shared }, return: null };
  for (let depth = 1; depth < 24; depth += 1) {
    fiber = { memoizedProps: { shared }, return: fiber };
  }
  runtime.document.body.__reactFiber$shared = fiber;
  const found = runtime.window.__codeyAppServerManagerFromReact((candidate, hostId) => (
    candidate === scope && hostId === "local" ? manager : null
  ));
  assert.equal(found, manager, "the deepest fiber is still scanned");
  assert.equal(enumerations, 1);
});

test("background completion reconcile backs off longer than other failed capabilities", async () => {
  for (const [feature, capMs] of [["reconcile", 300_000], ["usage", 30_000]]) {
    const runtime = loadInjection({ initialSessionId: "" });
    let discoveries = 0;
    const family = { kind: "signal-family" };
    const scope = {
      query: null,
      node: { familyBindings: new Map([[family, new Map([["local", {}]])]]) },
      chain: new Map(),
      get() {
        discoveries += 1;
        return null;
      },
      set() {},
      watch() {},
      when() {},
    };
    runtime.document.body.__reactFiber$backoff = { memoizedState: { scope }, return: null };
    const load = () => runtime.window.__codeyLoadCodexSessionController({ feature });
    for (let failure = 0; failure < 10; failure += 1) {
      await assert.rejects(load(), /暂不支持/);
      runtime.advanceTime(600_000);
    }
    await assert.rejects(load(), /暂不支持/);
    assert.equal(discoveries, 11, `${feature} retries after each expired backoff`);
    runtime.advanceTime(capMs - 1);
    await assert.rejects(load(), /暂不支持/);
    assert.equal(discoveries, 11, `${feature} skips discovery inside its backoff cap`);
    runtime.advanceTime(1);
    await assert.rejects(load(), /暂不支持/);
    assert.equal(discoveries, 12, `${feature} rediscovers once its backoff cap expires`);
  }
});

test("MCP reload prefers the patched AppServerRequestClient over fiber discovery", async () => {
  const requests = [];
  const runtime = loadInjection({ initialSessionId: "" });
  runtime.window.__codeyAppServerRequestClients = new Map([
    ["local", {
      sendRequest(...args) {
        requests.push(args);
        return {};
      },
    }],
  ]);
  assert.equal((await runtime.window.__codeyReloadMcpServers()).ok, true);
  assert.equal(JSON.stringify(requests), JSON.stringify([["config/mcpServer/reload", {}]]));
  assert.equal(runtime.window.__codeyCodexSessionController, null);
});

test("local usage and MCP reload never borrow a remote client or replay a failed request", async () => {
  const runtime = loadInjection({ initialSessionId: "" });
  const calls = [];
  const clients = runtime.window.__codeyAppServerRequestClients = new Map([
    ["remote", fakeRpcStub({ sendRequest: (method) => calls.push(method) })],
  ]);
  assert.equal((await runtime.window.__codeyReadAccountRateLimits()).status, "unavailable");
  await assert.rejects(runtime.window.__codeyReloadMcpServers(), { code: "codey_capability_unavailable" });
  assert.deepEqual(calls, []);
  clients.set("local", fakeRpcStub({
    sendRequest: async (method) => { calls.push(method); throw new Error("host rejected request"); },
  }));
  await assert.rejects(runtime.window.__codeyReloadMcpServers(), /host rejected request/);
  await assert.rejects(runtime.window.__codeyReadAccountRateLimits(), /host rejected request/);
  assert.deepEqual(calls, ["config/mcpServer/reload", "account/rateLimits/read"]);
});

test("MCP reload awaits the native request without restarting or resuming a task", async () => {
  const requests = [];
  let finish;
  const runtime = loadHostedManagerInjection({
    sendRequest(...args) {
      requests.push(args);
      return new Promise((resolve) => { finish = resolve; });
    },
  });
  let completed = false;
  const reload = runtime.window.__codeyReloadMcpServers().then((value) => {
    completed = true;
    return value;
  });
  await flushMicrotasks();
  assert.equal(JSON.stringify(requests), JSON.stringify([["config/mcpServer/reload", {}]]));
  assert.equal(completed, false);
  finish({});
  assert.equal((await reload).ok, true);
  assert.equal(runtime.window.__codeyPageCapabilities.mcpReload.status, "available");
});

test("MCP reload propagates protocol errors and can be retried", async () => {
  let fail = true;
  const runtime = loadHostedManagerInjection({
    sendRequest() {
      return fail ? Promise.reject(new Error("Unknown method")) : Promise.resolve({});
    },
  });
  await assert.rejects(runtime.window.__codeyReloadMcpServers(), /Unknown method/);
  fail = false;
  assert.equal((await runtime.window.__codeyReloadMcpServers()).ok, true);
});

test("MCP reload reports an unavailable manager instead of using legacy session signals", async () => {
  const runtime = loadInjection({ initialSessionId: "" });
  await assert.rejects(runtime.window.__codeyReloadMcpServers(), { code: "codey_capability_unavailable" });
  assert.equal(runtime.window.__codeyPageCapabilities.mcpReload.status, "unavailable");
});

test("RPC function stubs do not advertise unavailable in-place deletion methods", async () => {
  const calls = [];
  const rpc = new Proxy({}, {
    get(_target, method) {
      return async () => {
        calls.push(method);
        throw new TypeError(`'${String(method)}' is not a function.`);
      };
    },
  });
  const runtime = loadInjection({
    initialSessionId: "",
    codexSessionController: { kind: "manager", manager: rpc },
    selectedTurnIds: ["turn-1"],
  });
  await assert.rejects(
    runtime.window.__codeyLoadCodexSessionController({ feature: "deleteMessages" }),
    { code: "codey_capability_unavailable" },
  );
  runtime.setSessionId("session-1");
  await runtime.window.__codeyDeleteSelectedMessages();
  assert.deepEqual(calls, []);
  assert.equal(runtime.bridgeCalls.some((call) => call.path === "/session/delete-messages"), false);
});

test("failed discovery backs off independently and recovers when a hosted manager appears", async () => {
  let reads = 0;
  let connected = false;
  const family = { kind: "signal-family" };
  const rpc = fakeRpcStub({ sendRequest: () => ({ rateLimits: {} }) });
  const runtime = loadInjection({ initialSessionId: "" });
  const scope = {
    query: null,
    node: { familyBindings: new Map([[family, new Map([["local", {}]])]]) },
    chain: new Map(),
    get() {
      reads += 1;
      return connected ? { status: "ready", client: { hostId: "local", rpc } } : null;
    },
    set() {},
    watch() {},
    when() {},
  };
  runtime.document.body.__reactFiber$hostedBackoff = { memoizedState: { scope }, return: null };
  await assert.rejects(runtime.window.__codeyLoadCodexSessionController({ feature: "deleteMessages" }), { code: "codey_capability_unavailable" });
  const firstReads = reads;
  await assert.rejects(runtime.window.__codeyLoadCodexSessionController({ feature: "deleteMessages" }));
  assert.equal(reads, firstReads);
  runtime.advanceTime(1_000);
  await assert.rejects(runtime.window.__codeyLoadCodexSessionController({ feature: "deleteMessages" }));
  assert.ok(reads > firstReads);
  const secondReads = reads;
  runtime.advanceTime(1_000);
  await assert.rejects(runtime.window.__codeyLoadCodexSessionController({ feature: "deleteMessages" }));
  assert.equal(reads, secondReads, "second failure waits two seconds");
  runtime.advanceTime(2_000);
  connected = true;
  const controller = await runtime.window.__codeyLoadCodexSessionController({ feature: "deleteMessages" });
  assert.equal(controller.reloadsConversationAfterDeletion, true);
  assert.equal(runtime.window.__codeyPageCapabilities.deleteMessages.status, "available");
  assert.ok((await runtime.window.__codeyReadAccountRateLimits()).rateLimits);
});

test("resets the reconciliation interval when the visible session changes", async () => {
  const events = [];
  const runtime = loadInjection({
    codexSessionController: createRecoveryController(events),
  });
  await flushMicrotasks();

  assert.equal(events.length, 1);
  runtime.setSessionId("session-2");
  assert.equal(await runtime.window.__codeyReconcileStaleCompletedTask(), true);
  assert.deepEqual(
    events.map((event) => event.payload.conversationId),
    ["session-1", "session-2"],
  );
});

test("rejects a stale result and reconciles the task opened while a request was in flight", async () => {
  const events = [];
  let deferReconcile = false;
  let resolveReconcile;
  const runtime = loadInjection({
    codexSessionController: createRecoveryController(events, {
      async reconcileCompletedConversation(payload) {
        events.push({ payload, type: "reconcile" });
        if (!deferReconcile || payload.conversationId !== "session-1") return false;
        return new Promise((resolve) => {
          resolveReconcile = resolve;
        });
      },
    }),
  });
  await flushMicrotasks();

  deferReconcile = true;
  runtime.advanceTime(15_000);
  const reconciliation = runtime.window.__codeyReconcileStaleCompletedTask();
  await flushMicrotasks();
  runtime.setSessionId("session-2");
  runtime.emitMutations([{
    type: "childList",
    target: new FakeElement(),
    addedNodes: [],
    removedNodes: [],
  }]);
  await flushMicrotasks();
  assert.deepEqual(events.map((event) => event.payload.conversationId), ["session-1", "session-1"]);
  resolveReconcile(true);

  assert.equal(await reconciliation, false);
  await flushMicrotasks();
  assert.deepEqual(
    events.map((event) => event.payload.conversationId),
    ["session-1", "session-1", "session-2"],
  );
});



test("deletes selected turns in place without evicting or resuming the conversation", async () => {
  const events = [];
  let runtime;
  runtime = loadInjection({
    turnIds: ["turn-1", "turn-2"],
    selectedTurnIds: ["turn-1"],
    codexSessionController: createRecoveryController([], {
      async prepareMessageDeletion(sessionId) {
        assert.equal(sessionId, "session-1");
        events.push("prepare");
        assert.deepEqual(runtime.getVisibleTurnIds(), ["turn-1", "turn-2"]);
      },
      async finishMessageDeletion(sessionId, messageIds) {
        assert.equal(sessionId, "session-1");
        assert.deepEqual([...messageIds], ["turn-1"]);
        events.push("finish");
      },
      async discardConversation() { assert.fail("must not evict the conversation"); },
      async resumeConversation() { assert.fail("must not resume the conversation"); },
      async refreshRecentConversations() { assert.fail("must not reload the sidebar"); },
    }),
    bridgeHandler: async (path) => {
      if (path !== "/session/delete-messages") return { status: "ok" };
      events.push("persist");
      assert.deepEqual(runtime.getVisibleTurnIds(), ["turn-1", "turn-2"]);
      return { status: "ok", deleted: 1 };
    },
  });
  const remainingRow = runtime.getTurnRow(1);
  await runtime.window.__codeyDeleteSelectedMessages();
  assert.deepEqual(events, ["prepare", "persist", "finish"]);
  assert.deepEqual(runtime.getVisibleTurnIds(), ["turn-2"]);
  assert.equal(runtime.getTurnRow(1), remainingRow);
  assert.equal(runtime.getReloadCount(), 0);
  assert.deepEqual(runtime.alerts, []);
});

test("persistent deletion waits for the native subscription to be released", async () => {
  let release;
  let deleteCalls = 0;
  const runtime = loadInjection({
    selectedTurnIds: ["turn-1"],
    codexSessionController: createRecoveryController([], {
      prepareMessageDeletion() { return new Promise((resolve) => { release = resolve; }); },
    }),
    bridgeHandler: async (path) => {
      if (path === "/session/delete-messages") deleteCalls += 1;
      return { status: "ok", deleted: 1 };
    },
  });
  const pending = runtime.window.__codeyDeleteSelectedMessages();
  await flushMicrotasks();
  assert.equal(deleteCalls, 0);
  assert.deepEqual(runtime.getVisibleTurnIds(), ["turn-1"]);
  release();
  await pending;
  assert.equal(deleteCalls, 1);
});

test("deletes a new conversation fragment with its canonical active sidebar id", async () => {
  const conversationId = "019f8339-ddc1-7652-8922-13e2b52d0d00";
  const activeThread = new FakeElement({
    "data-app-action-sidebar-thread-active": "true",
    "data-app-action-sidebar-thread-id": "local:client-new-thread:temporary-id",
  });
  activeThread.__reactFiber$test = {
    memoizedProps: {},
    pendingProps: null,
    return: {
      memoizedProps: { entry: { conversationId } },
      pendingProps: null,
      return: null,
    },
  };
  const events = [];
  const reconcileEvents = [];
  const runtime = loadInjection({
    initialSessionId: "client-new-thread:temporary-id",
    selectedTurnIds: ["turn-1"],
    sessionElements: {
      '[data-app-action-sidebar-thread-active="true"]': [activeThread],
    },
    codexSessionController: createRecoveryController(reconcileEvents, {
      async prepareMessageDeletion(sessionId) { events.push(["prepare", sessionId]); },
      async finishMessageDeletion(sessionId, messageIds) {
        events.push(["finish", sessionId, [...messageIds]]);
      },
    }),
    bridgeHandler: async (path, payload) => {
      if (path === "/session/delete-messages") {
        events.push(["persist", payload.sessionId]);
        return { status: "ok", deleted: 1 };
      }
      return { status: "ok" };
    },
  });

  await runtime.window.__codeyDeleteSelectedMessages();

  assert.deepEqual(events, [
    ["prepare", conversationId],
    ["persist", conversationId],
    ["finish", conversationId, ["turn-1"]],
  ]);
  assert.deepEqual(runtime.alerts, []);
});

test("a new conversation cannot delete turns through a stale active sidebar row", async () => {
  const oldId = "019f8339-ddc1-7652-8922-13e2b52d0d00";
  for (const id of [`local:${oldId}`, "local:client-new-thread:old", "local:client-new-thread:new"]) {
    const activeThread = new FakeElement({
      "data-app-action-sidebar-thread-active": "true",
      "data-app-action-sidebar-thread-id": id,
    });
    if (id === "local:client-new-thread:new") {
      // 当前行尚未获得正式 ID，列表中只有相邻会话已有 ID。
      activeThread.__reactFiber$test = {
        memoizedProps: { entry: {} },
        return: { memoizedProps: { children: [{ props: { entry: { conversationId: oldId } } }, {}] } },
      };
    } else {
      activeThread.setAttribute("data-sidebar-archive-thread-id", oldId);
    }
    const prepared = [];
    const runtime = loadInjection({
      initialSessionId: "client-new-thread:new",
      selectedTurnIds: ["turn-1"],
      sessionElements: { '[data-app-action-sidebar-thread-active="true"]': [activeThread] },
      codexSessionController: createRecoveryController([], {
        async prepareMessageDeletion(sessionId) { prepared.push(sessionId); },
        async finishMessageDeletion() {},
      }),
    });
    await runtime.window.__codeyDeleteSelectedMessages();
    assert.deepEqual(runtime.confirmations, []);
    assert.deepEqual(prepared, []);
    assert.equal(runtime.bridgeCalls.some((call) => call.path === "/session/delete-messages"), false);
    assert.match(runtime.alerts[0], /会话/);
  }
});

test("reports a failed in-place update without reloading the conversation", async () => {
  const runtime = loadInjection({
    selectedTurnIds: ["turn-1"],
    codexSessionController: createRecoveryController([], {
      async finishMessageDeletion() { throw new Error("state update failed"); },
      async resumeConversation() { assert.fail("must not resume after failure"); },
    }),
    bridgeHandler: async () => ({ status: "ok", deleted: 1 }),
  });
  await runtime.window.__codeyDeleteSelectedMessages();
  assert.equal(runtime.alerts.length, 1);
  assert.match(runtime.alerts[0], /页面状态更新失败/);
  assert.equal(runtime.getReloadCount(), 0);
});

test("deletion uses the visible composer and excludes selected rows in cached conversations", async () => {
  const hiddenComposer = new FakeElement({ "data-above-composer-conversation-id": "old-session" });
  hiddenComposer.layoutHidden = true;
  const visibleComposer = new FakeElement({ "data-above-composer-conversation-id": "local:current-session" });
  const hiddenConversation = new FakeElement({ "data-conversation-id": "old-session" });
  hiddenConversation.layoutHidden = true;
  const discarded = [];
  const runtime = loadInjection({
    initialSessionId: "stale-session",
    turnIds: ["old-turn", "current-turn"],
    hiddenTurnIds: ["old-turn"],
    selectedTurnIds: ["old-turn", "current-turn"],
    sessionElements: {
      "[data-above-composer-conversation-id]": [hiddenComposer, visibleComposer],
    },
    codexSessionController: createRecoveryController([], {
      async prepareMessageDeletion(sessionId) { discarded.push(sessionId); },
    }),
    bridgeHandler: async () => ({ status: "ok", deleted: 1 }),
  });

  await runtime.window.__codeyDeleteSelectedMessages();

  assert.equal(runtime.window.__codeyGetSessionId(), "current-session");
  assert.deepEqual(discarded, ["current-session"]);
  const requests = runtime.bridgeCalls.filter((call) => call.path === "/session/delete-messages");
  assert.equal(requests.length, 1);
  for (const request of requests) {
    assert.deepEqual(JSON.parse(JSON.stringify(request.payload)), {
      sessionId: "current-session", messageIds: ["current-turn"],
    });
  }
  assert.equal(runtime.getTurnRow(0).removed, false);
  assert.equal(runtime.getTurnRow(1).removed, true);
  assert.deepEqual(runtime.alerts, []);
});

test("switching retained conversations never copies selections into another session", async () => {
  const first = new FakeElement({ "data-above-composer-conversation-id": "first-session" });
  const second = new FakeElement({ "data-above-composer-conversation-id": "second-session" });
  second.layoutHidden = true;
  const runtime = loadInjection({
    turnIds: ["first-turn", "second-turn"],
    hiddenTurnIds: ["second-turn"],
    selectedTurnIds: ["first-turn"],
    sessionElements: { "[data-above-composer-conversation-id]": [first, second] },
    codexSessionController: createRecoveryController([]),
    bridgeHandler: async () => ({ status: "ok", deleted: 1 }),
  });
  first.layoutHidden = true;
  second.layoutHidden = false;
  runtime.getTurnRow(0).layoutHidden = true;
  runtime.getTurnRow(1).layoutHidden = false;
  runtime.window.__codeyInstallMessageSelection();
  await runtime.window.__codeyDeleteSelectedMessages();
  assert.equal(runtime.bridgeCalls.some((call) => call.path === "/session/delete-messages"), false);

  runtime.getTurnRow(1).classList.add("codey-message-selected");
  runtime.window.__codeyInstallMessageSelection();
  await runtime.window.__codeyDeleteSelectedMessages();
  const request = runtime.bridgeCalls.find((call) => call.path === "/session/delete-messages");
  assert.deepEqual(JSON.parse(JSON.stringify(request.payload)), {
    sessionId: "second-session", messageIds: ["second-turn"],
  });
  assert.equal(runtime.getTurnRow(0).removed, false);
});

test("hides the selection toolbar when leaving for a page without turns", () => {
  const runtime = loadInjection({ turnIds: ["turn-1"], selectedTurnIds: ["turn-1"] });
  runtime.window.__codeyInstallMessageSelection();
  assert.equal(runtime.toolbar.hidden, false);

  // 同一会话的行被虚拟列表暂时移除时仍保留已选轮次。
  const [row] = runtime.removeTurnRows();
  runtime.window.__codeyInstallMessageSelection();
  assert.equal(runtime.toolbar.hidden, false);

  runtime.setSessionId("client-new-thread:draft");
  runtime.window.__codeyInstallMessageSelection();
  assert.equal(runtime.toolbar.hidden, true);

  // 返回原对话时可能先扫描到没有轮次的区域，已选轮次仍在，工具条要重新出现。
  runtime.setSessionId("session-1");
  runtime.window.__codeyInstallMessageSelection();
  assert.equal(runtime.toolbar.hidden, false);
  runtime.appendExistingRow(row);
  runtime.window.__codeyInstallMessageSelection();
  assert.equal(runtime.toolbar.hidden, false);
});

test("syncs the toolbar through navigation mutations before turns mount", () => {
  const runtime = loadInjection({ selectedTurnIds: ["turn-1"] });
  const target = new TreeElement();
  target.isConnected = true;
  const composer = new TreeElement({ "data-above-composer-conversation-id": "session-1" });
  const mutate = (mutation) => {
    runtime.emitMutations([mutation]);
    runtime.flushTimers();
  };
  assert.equal(runtime.toolbar.hidden, false);

  const removedNodes = runtime.removeTurnRows();
  mutate({ type: "childList", target, removedNodes, addedNodes: [] });
  assert.equal(runtime.toolbar.hidden, false);
  runtime.setSessionId("");
  mutate({ type: "childList", target, removedNodes: [composer], addedNodes: [] });
  assert.equal(runtime.toolbar.hidden, true);
  runtime.setSessionId("session-1");
  const wrapper = target.appendChild(new TreeElement());
  wrapper.appendChild(new TreeElement({ "data-app-action-sidebar-thread-row": "true" }));
  wrapper.appendChild(composer);
  mutate({ type: "childList", target, removedNodes: [], addedNodes: [wrapper] });
  assert.equal(runtime.toolbar.hidden, false);

  runtime.setSessionId("client-new-thread:draft");
  composer.setAttribute("data-above-composer-conversation-id", "client-new-thread:draft");
  mutate({ type: "attributes", target: composer, attributeName: "data-above-composer-conversation-id" });
  assert.equal(runtime.toolbar.hidden, true);
  runtime.setSessionId("session-1");
  composer.setAttribute("data-above-composer-conversation-id", "session-1");
  mutate({ type: "attributes", target: composer, attributeName: "data-above-composer-conversation-id" });
  assert.equal(runtime.toolbar.hidden, false);
});

test("syncs the toolbar when only the active sidebar thread changes", () => {
  const sidebar = new TreeElement({
    "data-app-action-sidebar-thread-row": "true",
    "data-app-action-sidebar-thread-id": "local:session-1",
  });
  sidebar.isConnected = true;
  const active = [sidebar];
  const runtime = loadInjection({
    initialSessionId: "",
    selectedTurnIds: ["turn-1"],
    sessionElements: { '[data-app-action-sidebar-thread-active="true"]': active },
  });
  runtime.removeTurnRows();
  assert.equal(runtime.toolbar.hidden, false);
  const mutation = { type: "attributes", target: sidebar, attributeName: "data-app-action-sidebar-thread-active" };
  active.pop();
  runtime.emitMutations([mutation]);
  runtime.flushTimers();
  assert.equal(runtime.toolbar.hidden, true);
  active.push(sidebar);
  runtime.emitMutations([mutation]);
  runtime.flushTimers();
  assert.equal(runtime.toolbar.hidden, false);
});

test("empty sidebar scans neither query the page nor rewrite the selection toolbar", () => {
  const runtime = loadInjection({ selectedTurnIds: ["turn-1"] });
  const sidebar = new TreeElement({ "data-app-action-sidebar-thread-row": "true" });
  sidebar.isConnected = true;
  const assertLocalScans = () => {
    const { document, toolbar } = runtime;
    const { querySelector, querySelectorAll } = document;
    const hidden = toolbar.hidden;
    document.querySelector = document.querySelectorAll = (selector) => assert.fail(`global query: ${selector}`);
    Object.defineProperty(toolbar, "hidden", {
      configurable: true,
      get: () => hidden,
      set: () => assert.fail("unexpected toolbar write"),
    });
    try {
      for (let i = 0; i < 20; i += 1) runtime.window.__codeyInstallMessageSelection(sidebar);
      runtime.emitMutations([{ type: "attributes", target: sidebar, attributeName: "class" }]);
      runtime.flushTimers();
    } finally {
      Object.assign(document, { querySelector, querySelectorAll });
      Object.defineProperty(toolbar, "hidden", { configurable: true, value: hidden, writable: true });
    }
  };
  assert.equal(runtime.toolbar.hidden, false);
  assertLocalScans();

  runtime.removeTurnRows();
  runtime.setSessionId("session-2");
  const rows = Array.from({ length: 100 }, (_, index) => runtime.appendTurn(`second-${index}`));
  runtime.window.__codeyInstallMessageSelection();
  assert.equal(runtime.toolbar.hidden, true);
  for (const row of rows) row.getClientRects = () => assert.fail("unexpected turn layout read");
  assertLocalScans();
});

test("serializes concurrent partial deletion requests", async () => {
  let release;
  let dispatchCalls = 0;
  let deleteCalls = 0;
  const runtime = loadInjection({
    turnIds: ["turn-1"], selectedTurnIds: ["turn-1"],
    codexSessionController: createRecoveryController([], {
      prepareMessageDeletion() {
        dispatchCalls += 1;
        return new Promise((resolve) => { release = resolve; });
      },
    }),
    bridgeHandler: async (path) => {
      if (path === "/session/delete-messages") deleteCalls += 1;
      return { status: "ok", deleted: 1 };
    },
  });

  const first = runtime.window.__codeyDeleteSelectedMessages();
  await flushMicrotasks();
  const second = runtime.window.__codeyDeleteSelectedMessages();
  await flushMicrotasks();

  assert.equal(dispatchCalls, 1);
  assert.equal(deleteCalls, 0);
  release();
  await Promise.all([first, second]);
  assert.equal(deleteCalls, 1);
});

test("does not hide a row when an index database remains unsupported", async () => {
  const runtime = loadInjection({
    turnIds: ["turn-unsupported"],
    selectedTurnIds: ["turn-unsupported"],
    codexSessionController: createRecoveryController([]),
    bridgeHandler: async (path) => (
      path === "/session/delete-messages"
        ? {
          status: "ok",
          deleted: 1,
          unsupportedDatabases: ["thread_history_1.sqlite"],
        }
        : { status: "ok" }
    ),
  });

  await runtime.window.__codeyDeleteSelectedMessages();

  assert.deepEqual(runtime.getVisibleTurnIds(), ["turn-unsupported"]);
  assert.match(runtime.alerts[0], /索引数据库未完成清理/);
});

test("failed host release never sends a destructive delete request", async () => {
  const runtime = loadInjection({
    turnIds: ["turn-1"], selectedTurnIds: ["turn-1"],
    codexSessionController: createRecoveryController([], {
      async prepareMessageDeletion() { throw new Error("unsubscribe failed"); },
    }),
  });
  await runtime.window.__codeyDeleteSelectedMessages();
  assert.equal(runtime.bridgeCalls.some((call) => call.path === "/session/delete-messages"), false);
  assert.deepEqual(runtime.getVisibleTurnIds(), ["turn-1"]);
  assert.match(runtime.alerts[0], /unsubscribe failed/);
});

test("removes a hard-deleted turn and rejects a stale React rerender", async () => {
  let deleteCalls = 0;
  const runtime = loadInjection({
    turnIds: ["turn-1", "turn-2"],
    selectedTurnIds: ["turn-1"],
    codexSessionController: createRecoveryController([]),
    bridgeHandler: async (path) => {
      if (path !== "/session/delete-messages") return { status: "ok" };
      deleteCalls += 1;
      return { status: "ok", deleted: deleteCalls === 1 ? 1 : 0 };
    },
  });

  await runtime.window.__codeyDeleteSelectedMessages();

  assert.deepEqual(runtime.getVisibleTurnIds(), ["turn-2"]);
  assert.equal(runtime.getReloadCount(), 0);

  runtime.appendTurn("turn-1");
  runtime.window.__codeyInstallMessageSelection();
  assert.deepEqual(runtime.getVisibleTurnIds(), ["turn-2"]);
});

test("removes a hard-deleted turn remounted during the in-place update", async () => {
  let runtime;
  const controller = createRecoveryController([], {
    async finishMessageDeletion() {
      runtime.appendTurn("turn-1");
    },
  });
  runtime = loadInjection({
    turnIds: ["turn-1", "turn-2"],
    selectedTurnIds: ["turn-1"],
    codexSessionController: controller,
    bridgeHandler: async (path) => (
      path === "/session/delete-messages"
        ? { status: "ok", deleted: 1 }
        : { status: "ok" }
    ),
  });

  await runtime.window.__codeyDeleteSelectedMessages();

  assert.deepEqual(runtime.getVisibleTurnIds(), ["turn-2"]);
  runtime.flushTimers();
  assert.deepEqual(runtime.getVisibleTurnIds(), ["turn-2"]);
});

test("removes a hard-deleted remounted turn row before showing success", async () => {
  let runtime;
  let remountedRow;
  const controller = createRecoveryController([], {
    async finishMessageDeletion() {
      remountedRow = new FakeElement({
        "data-turn-key": "turn-1",
      });
      runtime.appendExistingRow(remountedRow);
    },
  });
  runtime = loadInjection({
    turnIds: ["turn-1", "turn-2"],
    selectedTurnIds: ["turn-1"],
    codexSessionController: controller,
    bridgeHandler: async (path) => (
      path === "/session/delete-messages"
        ? { status: "ok", deleted: 1 }
        : { status: "ok" }
    ),
  });

  await runtime.window.__codeyDeleteSelectedMessages();

  assert.equal(remountedRow.removed, true);
  assert.deepEqual(runtime.getVisibleTurnIds(), ["turn-2"]);
});

test("updates both the resolved turn id and original tail selector without another deletion request", async () => {
  const tailKey = "history-content:tail:0:local:temporary-id";
  let deleteCalls = 0;
  let updatedIds;
  const runtime = loadInjection({
    turnIds: [tailKey],
    selectedTurnIds: [tailKey],
    codexSessionController: createRecoveryController([], {
      finishMessageDeletion(_sessionId, messageIds) { updatedIds = [...messageIds]; },
    }),
    bridgeHandler: async (path) => {
      if (path !== "/session/delete-messages") return { status: "ok" };
      deleteCalls += 1;
      return {
        status: "ok",
        deleted: deleteCalls === 1 ? 1 : 0,
        resolvedMessageIds: ["stable-last-turn"],
      };
    },
  });

  await runtime.window.__codeyDeleteSelectedMessages();

  const deletions = runtime.bridgeCalls.filter(
    (call) => call.path === "/session/delete-messages",
  );
  assert.equal(deletions.length, 1);
  assert.deepEqual(JSON.parse(JSON.stringify(deletions[0].payload.messageIds)), [tailKey]);
  assert.deepEqual(updatedIds, [tailKey, "stable-last-turn"]);
  assert.deepEqual(runtime.getVisibleTurnIds(), []);
  assert.deepEqual(runtime.alerts, []);
});

test("keeps a turn visible when no persisted turn was deleted", async () => {
  let deleteCalls = 0;
  let dispatcherCalls = 0;
  const runtime = loadInjection({
    turnIds: ["failed-turn"],
    selectedTurnIds: ["failed-turn"],
    codexSessionController: createRecoveryController([], {
      prepareMessageDeletion() { dispatcherCalls += 1; },
      finishMessageDeletion(_sessionId, messageIds) { assert.deepEqual([...messageIds], []); },
    }),
    bridgeHandler: async (path) => {
      if (path !== "/session/delete-messages") return { status: "ok" };
      deleteCalls += 1;
      return { status: "ok", deleted: 0 };
    },
  });

  await runtime.window.__codeyDeleteSelectedMessages();

  assert.equal(deleteCalls, 1);
  assert.equal(dispatcherCalls, 1);
  assert.deepEqual(runtime.getVisibleTurnIds(), ["failed-turn"]);
  assert.equal(runtime.alerts.length, 1);
  assert.match(runtime.alerts[0], /未在会话文件中找到所选轮次/);

  runtime.appendTurn("failed-turn");
  runtime.window.__codeyInstallMessageSelection();
  assert.deepEqual(runtime.getVisibleTurnIds(), ["failed-turn", "failed-turn"]);
});

test("reports a rejected delete bridge call without hiding the selected turn", async () => {
  const runtime = loadInjection({
    turnIds: ["bridge-failed-turn"],
    selectedTurnIds: ["bridge-failed-turn"],
    codexSessionController: createRecoveryController([]),
    bridgeHandler: async (path) => {
      if (path === "/session/delete-messages") throw new Error("bridge stopped");
      return { status: "ok" };
    },
  });

  await runtime.window.__codeyDeleteSelectedMessages();

  assert.deepEqual(runtime.getVisibleTurnIds(), ["bridge-failed-turn"]);
  assert.equal(runtime.alerts.length, 1);
  assert.match(runtime.alerts[0], /删除失败：bridge stopped/);
});

test("keeps all selected rows visible when only part of a delete is confirmed", async () => {
  const runtime = loadInjection({
    turnIds: ["turn-1", "turn-2"],
    selectedTurnIds: ["turn-1", "turn-2"],
    codexSessionController: createRecoveryController([]),
    bridgeHandler: async (path) => (
      path === "/session/delete-messages"
        ? { status: "ok", deleted: 1 }
        : { status: "ok" }
    ),
  });

  await runtime.window.__codeyDeleteSelectedMessages();

  assert.deepEqual(runtime.getVisibleTurnIds(), ["turn-1", "turn-2"]);
  assert.equal(runtime.alerts.length, 1);
  assert.match(runtime.alerts[0], /只永久删除了 1\/2 轮对话/);
});

test("normalizes Codex history-content turn keys to rollout turn ids", () => {
  const runtime = loadInjection();
  const row = new FakeElement({
    "data-turn-key": "history-content:turn:019ff498-5f1c-7452-aac5-88e4eb99e657",
  });

  assert.equal(
    runtime.window.__codeyGetMessageId(row),
    "019ff498-5f1c-7452-aac5-88e4eb99e657",
  );
});

test("deletes an interrupted turn and its userless continuation as one logical round", async () => {
  const runtime = loadInjection({
    turnIds: [],
    codexSessionController: createRecoveryController([]),
    bridgeHandler: async (path) => (
      path === "/session/delete-messages"
        ? {
          status: "ok",
          deleted: 2,
          resolvedMessageIds: ["stable-interrupted-turn", "stable-continued-turn"],
        }
        : { status: "ok" }
    ),
  });
  const wrapper = new TreeElement({ "data-message-author-role": "assistant" });
  wrapper.isConnected = true;
  const interrupted = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "history-content:turn:stable-interrupted-turn",
  }), {
    items: [{ type: "userMessage" }, { type: "commandExecution" }],
    status: "interrupted",
    turnId: "stable-interrupted-turn",
  }));
  const continued = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "history-content:turn:stable-continued-turn",
  }), {
    items: [{ type: "commandExecution" }, { type: "final_answer" }],
    status: "completed",
    turnId: "stable-continued-turn",
  }));
  runtime.appendExistingRow(interrupted);
  runtime.appendExistingRow(continued);

  runtime.window.__codeyInstallMessageSelection(wrapper);

  assert.equal(interrupted.dataset.codeyMessageId, "stable-interrupted-turn");
  assert.equal(continued.dataset.codeyMessageId, "stable-continued-turn");
  assert.equal(interrupted.dataset.codeyLogicalTurn, "anchor");
  assert.equal(continued.dataset.codeyLogicalTurn, "continuation");
  const interruptedButton = messageSelectButton(interrupted);
  const continuedButton = messageSelectButton(continued);
  assert.equal(interruptedButton.hidden, false);
  assert.equal(continuedButton.hidden, true);

  interruptedButton.dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });
  assert.equal(interrupted.classList.contains("codey-message-selected"), true);
  assert.equal(continued.classList.contains("codey-message-selected"), true);

  await runtime.window.__codeyDeleteSelectedMessages();

  const deletion = runtime.bridgeCalls.find(
    (call) => call.path === "/session/delete-messages",
  );
  assert.deepEqual(JSON.parse(JSON.stringify(deletion?.payload)), {
    sessionId: "session-1",
    messageIds: ["stable-interrupted-turn", "stable-continued-turn"],
  });
  assert.match(runtime.confirmations[0], /删除 1 轮对话/);
  assert.deepEqual(runtime.getVisibleTurnIds(), []);
});

test("does not mistake a response id for a stable tail turn id", () => {
  const runtime = loadInjection();
  const tailKey = "history-content:tail:0:local:temporary-tail";
  const row = new FakeElement({ "data-turn-key": tailKey });
  row.__reactFiber$test = {
    memoizedProps: {
      response: { id: "resp-not-a-rollout-turn" },
    },
    return: null,
  };

  assert.equal(runtime.window.__codeyGetMessageId(row), tailKey);
});

test("waits for non-user continuation content before grouping an empty hydrated tail", () => {
  const runtime = loadInjection({ turnIds: [] });
  const wrapper = new TreeElement();
  wrapper.isConnected = true;
  const interrupted = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-empty-tail-origin",
  }), {
    items: [{ type: "userMessage" }],
    status: "interrupted",
  }));
  const continued = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-empty-tail",
  }), {
    items: [],
    status: "completed",
  }));
  runtime.appendExistingRow(interrupted);
  runtime.appendExistingRow(continued);

  runtime.window.__codeyInstallMessageSelection(wrapper);
  assert.equal(interrupted.dataset.codeyLogicalTurn, "anchor");
  assert.equal(continued.dataset.codeyLogicalTurn, "anchor");

  attachReactTurn(continued, {
    items: [{ type: "commandExecution" }],
    status: "completed",
  });
  runtime.window.__codeyInstallMessageSelection();

  assert.equal(continued.dataset.codeyLogicalTurn, "continuation");
  assert.deepEqual(JSON.parse(interrupted.dataset.codeyMessageIds), [
    "turn-empty-tail-origin",
    "turn-empty-tail",
  ]);
});

test("normalizes a selected standalone tail when hydration merges it into the origin", async () => {
  const runtime = loadInjection({
    turnIds: [],
    codexSessionController: createRecoveryController([]),
    bridgeHandler: async (path) => (
      path === "/session/delete-messages"
        ? {
          status: "ok",
          deleted: 2,
          resolvedMessageIds: ["turn-selected-tail-origin", "turn-selected-tail"],
        }
        : { status: "ok" }
    ),
  });
  const wrapper = new TreeElement();
  wrapper.isConnected = true;
  const interrupted = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-selected-tail-origin",
  }), {
    items: [{ type: "userMessage" }],
    status: "interrupted",
  }));
  const continued = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-selected-tail",
  }), {
    items: [],
    status: "completed",
  }));
  runtime.appendExistingRow(interrupted);
  runtime.appendExistingRow(continued);
  runtime.window.__codeyInstallMessageSelection(wrapper);
  messageSelectButton(continued).dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });

  attachReactTurn(continued, {
    items: [{ type: "commandExecution" }],
    status: "completed",
  });
  runtime.window.__codeyInstallMessageSelection();
  assert.equal(interrupted.classList.contains("codey-message-selected"), true);
  assert.equal(continued.classList.contains("codey-message-selected"), true);

  await runtime.window.__codeyDeleteSelectedMessages();
  const deletion = runtime.bridgeCalls.find(
    (call) => call.path === "/session/delete-messages",
  );
  assert.deepEqual(JSON.parse(JSON.stringify(deletion?.payload)), {
    sessionId: "session-1",
    messageIds: ["turn-selected-tail-origin", "turn-selected-tail"],
  });
  assert.match(runtime.confirmations[0], /删除 1 轮对话/);
});

test("deselecting a hydrated logical group clears the earlier standalone selection", async () => {
  const runtime = loadInjection({
    turnIds: [],
    codexSessionController: createRecoveryController([]),
  });
  const wrapper = new TreeElement();
  wrapper.isConnected = true;
  const interrupted = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-cancel-tail-origin",
  }), {
    items: [{ type: "userMessage" }],
    status: "interrupted",
  }));
  const continued = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-cancel-tail",
  }), {
    items: [],
    status: "completed",
  }));
  runtime.appendExistingRow(interrupted);
  runtime.appendExistingRow(continued);
  runtime.window.__codeyInstallMessageSelection(wrapper);
  messageSelectButton(continued).dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });
  attachReactTurn(continued, {
    items: [{ type: "commandExecution" }],
    status: "completed",
  });
  runtime.window.__codeyInstallMessageSelection();

  messageSelectButton(interrupted).dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });
  await runtime.window.__codeyDeleteSelectedMessages();

  assert.equal(interrupted.classList.contains("codey-message-selected"), false);
  assert.equal(continued.classList.contains("codey-message-selected"), false);
  assert.equal(
    runtime.bridgeCalls.some((call) => call.path === "/session/delete-messages"),
    false,
  );
  assert.match(runtime.alerts.at(-1), /尚未选择任何一轮对话/);
});

test("retains every logical turn id when a continuation is virtualized away", () => {
  const runtime = loadInjection({ turnIds: [] });
  const wrapper = new TreeElement();
  wrapper.isConnected = true;
  const interrupted = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-virtual-origin",
  }), {
    items: [{ type: "userMessage" }],
    status: "interrupted",
  }));
  const continued = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-virtual-continuation",
  }), {
    items: [{ type: "commandExecution" }],
    status: "completed",
  }));
  runtime.appendExistingRow(interrupted);
  runtime.appendExistingRow(continued);

  runtime.window.__codeyInstallMessageSelection(wrapper);
  continued.remove();
  runtime.window.__codeyInstallMessageSelection();

  assert.deepEqual(JSON.parse(interrupted.dataset.codeyMessageIds), [
    "turn-virtual-origin",
    "turn-virtual-continuation",
  ]);
});

test("restores a complete logical group when only its continuation remounts", async () => {
  const runtime = loadInjection({
    turnIds: [],
    codexSessionController: createRecoveryController([]),
    bridgeHandler: async (path) => (
      path === "/session/delete-messages"
        ? {
          status: "ok",
          deleted: 2,
          resolvedMessageIds: ["turn-remount-origin", "turn-remount-continuation"],
        }
        : { status: "ok" }
    ),
  });
  const wrapper = new TreeElement();
  wrapper.isConnected = true;
  const interrupted = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-remount-origin",
  }), {
    items: [{ type: "userMessage" }],
    status: "interrupted",
  }));
  const continued = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-remount-continuation",
  }), {
    items: [{ type: "commandExecution" }],
    status: "completed",
  }));
  runtime.appendExistingRow(interrupted);
  runtime.appendExistingRow(continued);

  runtime.window.__codeyInstallMessageSelection(wrapper);
  interrupted.remove();
  continued.removed = false;
  runtime.window.__codeyInstallMessageSelection();

  assert.equal(continued.dataset.codeyLogicalTurn, "anchor");
  assert.equal(messageSelectButton(continued).hidden, false);
  assert.deepEqual(JSON.parse(continued.dataset.codeyMessageIds), [
    "turn-remount-origin",
    "turn-remount-continuation",
  ]);
  messageSelectButton(continued).dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });
  await runtime.window.__codeyDeleteSelectedMessages();

  const deletion = runtime.bridgeCalls.find(
    (call) => call.path === "/session/delete-messages",
  );
  assert.deepEqual(JSON.parse(JSON.stringify(deletion?.payload)), {
    sessionId: "session-1",
    messageIds: ["turn-remount-origin", "turn-remount-continuation"],
  });
});

test("promotes a mounted continuation when removal mutation detaches its anchor", () => {
  const runtime = loadInjection({ turnIds: [] });
  const wrapper = new TreeElement();
  wrapper.isConnected = true;
  const interrupted = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-remove-origin",
  }), {
    items: [{ type: "userMessage" }],
    status: "interrupted",
  }));
  const continued = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-remove-continuation",
  }), {
    items: [{ type: "commandExecution" }],
    status: "completed",
  }));
  runtime.appendExistingRow(interrupted);
  runtime.appendExistingRow(continued);
  runtime.window.__codeyInstallMessageSelection(wrapper);
  assert.equal(continued.dataset.codeyLogicalTurn, "continuation");

  wrapper.children.splice(wrapper.children.indexOf(interrupted), 1);
  interrupted.parentElement = null;
  interrupted.isConnected = false;
  interrupted.removed = true;
  runtime.emitMutations([{
    type: "childList",
    target: wrapper,
    addedNodes: [],
    removedNodes: [interrupted],
  }]);
  runtime.flushTimers();

  assert.equal(continued.dataset.codeyLogicalTurn, "anchor");
  assert.equal(messageSelectButton(continued).hidden, false);
  assert.deepEqual(JSON.parse(continued.dataset.codeyMessageIds), [
    "turn-remove-origin",
    "turn-remove-continuation",
  ]);
});

test("restores selection when a logical group remounts through a new continuation node", async () => {
  const runtime = loadInjection({
    turnIds: [],
    codexSessionController: createRecoveryController([]),
    bridgeHandler: async (path) => (
      path === "/session/delete-messages"
        ? {
          status: "ok",
          deleted: 2,
          resolvedMessageIds: ["turn-selected-origin", "turn-selected-continuation"],
        }
        : { status: "ok" }
    ),
  });
  const wrapper = new TreeElement();
  wrapper.isConnected = true;
  const interrupted = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-selected-origin",
  }), {
    items: [{ type: "userMessage" }],
    status: "interrupted",
  }));
  const continued = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-selected-continuation",
  }), {
    items: [{ type: "commandExecution" }],
    status: "completed",
  }));
  runtime.appendExistingRow(interrupted);
  runtime.appendExistingRow(continued);
  runtime.window.__codeyInstallMessageSelection(wrapper);
  messageSelectButton(interrupted).dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });

  for (const row of [interrupted, continued]) {
    const index = wrapper.children.indexOf(row);
    if (index >= 0) wrapper.children.splice(index, 1);
    row.parentElement = null;
    row.isConnected = false;
    row.removed = true;
  }
  const remounted = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-selected-continuation",
  }), {
    items: [{ type: "commandExecution" }],
    status: "completed",
  }));
  runtime.appendExistingRow(remounted);
  runtime.window.__codeyInstallMessageSelection(remounted);

  assert.equal(remounted.dataset.codeyLogicalTurn, "anchor");
  assert.equal(remounted.classList.contains("codey-message-selected"), true);
  assert.equal(messageSelectButton(remounted).getAttribute("aria-pressed"), "true");
  await runtime.window.__codeyDeleteSelectedMessages();
  const deletion = runtime.bridgeCalls.find(
    (call) => call.path === "/session/delete-messages",
  );
  assert.deepEqual(JSON.parse(JSON.stringify(deletion?.payload)), {
    sessionId: "session-1",
    messageIds: ["turn-selected-origin", "turn-selected-continuation"],
  });
  assert.match(runtime.confirmations[0], /删除 1 轮对话/);
});

test("uses the selected group as topology after the ordinary logical cache is evicted", async () => {
  const runtime = loadInjection({
    turnIds: [],
    codexSessionController: createRecoveryController([]),
    bridgeHandler: async (path) => (
      path === "/session/delete-messages"
        ? {
          status: "ok",
          deleted: 2,
          resolvedMessageIds: ["turn-evicted-origin", "turn-evicted-continuation"],
        }
        : { status: "ok" }
    ),
  });
  const wrapper = new TreeElement();
  wrapper.isConnected = true;
  const interrupted = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-evicted-origin",
  }), {
    items: [{ type: "userMessage" }],
    status: "interrupted",
  }));
  const continued = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-evicted-continuation",
  }), {
    items: [{ type: "commandExecution" }],
    status: "completed",
  }));
  runtime.appendExistingRow(interrupted);
  runtime.appendExistingRow(continued);
  runtime.window.__codeyInstallMessageSelection(wrapper);
  messageSelectButton(interrupted).dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });
  interrupted.removed = true;
  interrupted.isConnected = false;
  continued.removed = true;
  continued.isConnected = false;

  // Each filler consumes two topology keys. 2,048 groups displace the two
  // oldest target keys from the 4,096-key group-aware cache.
  for (let index = 0; index < 2_048; index += 1) {
    const filler = new TreeElement();
    filler.isConnected = true;
    filler.appendChild(attachReactTurn(new TreeElement({
      "data-turn-key": `turn-cache-filler-origin-${index}`,
    }), {
      items: [{ type: "userMessage" }],
      status: "interrupted",
    }));
    filler.appendChild(attachReactTurn(new TreeElement({
      "data-turn-key": `turn-cache-filler-continuation-${index}`,
    }), {
      items: [{ type: "commandExecution" }],
      status: "completed",
    }));
    runtime.window.__codeyInstallMessageSelection(filler);
  }

  const remountedOrigin = attachReactTurn(new TreeElement({
    "data-turn-key": "turn-evicted-origin",
  }), {
    items: [{ type: "userMessage" }],
    status: "interrupted",
  });
  remountedOrigin.isConnected = true;
  runtime.appendExistingRow(remountedOrigin);
  runtime.window.__codeyInstallMessageSelection(remountedOrigin);

  assert.deepEqual(JSON.parse(remountedOrigin.dataset.codeyMessageIds), [
    "turn-evicted-origin",
    "turn-evicted-continuation",
  ]);
  assert.equal(remountedOrigin.classList.contains("codey-message-selected"), true);
  await runtime.window.__codeyDeleteSelectedMessages();
  const deletion = runtime.bridgeCalls.find(
    (call) => call.path === "/session/delete-messages",
  );
  assert.deepEqual(JSON.parse(JSON.stringify(deletion?.payload)), {
    sessionId: "session-1",
    messageIds: ["turn-evicted-origin", "turn-evicted-continuation"],
  });
});

test("keeps the origin selected when a continuation row is reused for a new user turn", async () => {
  const runtime = loadInjection({
    turnIds: [],
    codexSessionController: createRecoveryController([]),
    bridgeHandler: async (path) => (
      path === "/session/delete-messages"
        ? {
          status: "ok",
          deleted: 2,
          resolvedMessageIds: ["turn-reuse-origin", "turn-reuse-continuation"],
        }
        : { status: "ok" }
    ),
  });
  const wrapper = new TreeElement();
  wrapper.isConnected = true;
  const interrupted = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-reuse-origin",
  }), {
    items: [{ type: "userMessage" }],
    status: "interrupted",
  }));
  const reused = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-reuse-continuation",
  }), {
    items: [{ type: "commandExecution" }],
    status: "completed",
  }));
  runtime.appendExistingRow(interrupted);
  runtime.appendExistingRow(reused);
  runtime.window.__codeyInstallMessageSelection(wrapper);
  messageSelectButton(interrupted).dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });

  reused.setAttribute("data-turn-key", "turn-reuse-new-user");
  attachReactTurn(reused, {
    items: [{ type: "userMessage" }, { type: "final_answer" }],
    status: "completed",
    turnId: "turn-reuse-new-user",
  });
  runtime.window.__codeyInstallMessageSelection();

  assert.equal(interrupted.classList.contains("codey-message-selected"), true);
  assert.equal(reused.classList.contains("codey-message-selected"), false);
  assert.equal(reused.dataset.codeyLogicalTurn, "anchor");
  assert.deepEqual(JSON.parse(interrupted.dataset.codeyMessageIds), [
    "turn-reuse-origin",
    "turn-reuse-continuation",
  ]);

  await runtime.window.__codeyDeleteSelectedMessages();
  const deletion = runtime.bridgeCalls.find(
    (call) => call.path === "/session/delete-messages",
  );
  assert.deepEqual(JSON.parse(JSON.stringify(deletion?.payload)), {
    sessionId: "session-1",
    messageIds: ["turn-reuse-origin", "turn-reuse-continuation"],
  });
  assert.deepEqual(runtime.getVisibleTurnIds(), ["turn-reuse-new-user"]);
});

test("invalidates a cached group when a non-member turn appears between its rows", () => {
  const runtime = loadInjection({ turnIds: [] });
  const wrapper = new TreeElement();
  wrapper.isConnected = true;
  const interrupted = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-gap-origin",
  }), {
    items: [{ type: "userMessage" }],
    status: "interrupted",
  }));
  const continued = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-gap-continuation",
  }), {
    items: [{ type: "commandExecution" }],
    status: "completed",
  }));
  runtime.appendExistingRow(interrupted);
  runtime.appendExistingRow(continued);
  runtime.window.__codeyInstallMessageSelection(wrapper);
  assert.equal(continued.dataset.codeyLogicalTurn, "continuation");

  const insertedUserTurn = attachReactTurn(new TreeElement({
    "data-turn-key": "turn-gap-new-user",
  }), {
    items: [{ type: "userMessage" }, { type: "final_answer" }],
    status: "completed",
  });
  insertedUserTurn.parentElement = wrapper;
  insertedUserTurn.isConnected = true;
  insertedUserTurn.removed = false;
  wrapper.children.splice(1, 0, insertedUserTurn);
  runtime.appendExistingRow(insertedUserTurn);
  runtime.window.__codeyInstallMessageSelection(wrapper);

  for (const row of [interrupted, insertedUserTurn, continued]) {
    assert.equal(row.dataset.codeyLogicalTurn, "anchor");
    assert.equal(messageSelectButton(row).hidden, false);
    assert.deepEqual(JSON.parse(row.dataset.codeyMessageIds), [
      row.dataset.codeyMessageId,
    ]);
  }
});

test("keeps only the old anchor selected when a cached continuation becomes a user turn", async () => {
  const runtime = loadInjection({
    turnIds: [],
    codexSessionController: createRecoveryController([]),
    bridgeHandler: async (path) => (
      path === "/session/delete-messages"
        ? {
          status: "ok",
          deleted: 1,
          resolvedMessageIds: ["turn-split-origin"],
        }
        : { status: "ok" }
    ),
  });
  const wrapper = new TreeElement();
  wrapper.isConnected = true;
  const interrupted = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-split-origin",
  }), {
    items: [{ type: "userMessage" }],
    status: "interrupted",
  }));
  const continued = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-split-continuation",
  }), {
    items: [{ type: "commandExecution" }],
    status: "completed",
  }));
  runtime.appendExistingRow(interrupted);
  runtime.appendExistingRow(continued);
  runtime.window.__codeyInstallMessageSelection(wrapper);
  messageSelectButton(interrupted).dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });
  assert.equal(continued.classList.contains("codey-message-selected"), true);

  attachReactTurn(continued, {
    items: [{ type: "userMessage" }, { type: "final_answer" }],
    status: "completed",
  });
  runtime.window.__codeyInstallMessageSelection();

  assert.equal(interrupted.dataset.codeyLogicalTurn, "anchor");
  assert.equal(continued.dataset.codeyLogicalTurn, "anchor");
  assert.equal(interrupted.classList.contains("codey-message-selected"), true);
  assert.equal(continued.classList.contains("codey-message-selected"), false);
  assert.equal(messageSelectButton(interrupted).getAttribute("aria-pressed"), "true");
  assert.equal(messageSelectButton(continued).getAttribute("aria-pressed"), "false");
  await runtime.window.__codeyDeleteSelectedMessages();
  const deletion = runtime.bridgeCalls.find(
    (call) => call.path === "/session/delete-messages",
  );
  assert.deepEqual(JSON.parse(JSON.stringify(deletion?.payload)), {
    sessionId: "session-1",
    messageIds: ["turn-split-origin"],
  });
  assert.match(runtime.confirmations[0], /删除 1 轮对话/);
});

test("shrinks an offscreen selected group when its visible continuation becomes a user turn", async () => {
  const runtime = loadInjection({
    turnIds: [],
    codexSessionController: createRecoveryController([]),
    bridgeHandler: async (path) => (
      path === "/session/delete-messages"
        ? {
          status: "ok",
          deleted: 1,
          resolvedMessageIds: ["turn-offscreen-origin"],
        }
        : { status: "ok" }
    ),
  });
  const wrapper = new TreeElement();
  wrapper.isConnected = true;
  const interrupted = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-offscreen-origin",
  }), {
    items: [{ type: "userMessage" }],
    status: "interrupted",
  }));
  const continued = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-offscreen-continuation",
  }), {
    items: [{ type: "commandExecution" }],
    status: "completed",
  }));
  runtime.appendExistingRow(interrupted);
  runtime.appendExistingRow(continued);
  runtime.window.__codeyInstallMessageSelection(wrapper);
  messageSelectButton(interrupted).dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });

  wrapper.children.splice(wrapper.children.indexOf(interrupted), 1);
  interrupted.parentElement = null;
  interrupted.isConnected = false;
  interrupted.removed = true;
  attachReactTurn(continued, {
    items: [{ type: "userMessage" }, { type: "final_answer" }],
    status: "completed",
  });
  runtime.window.__codeyInstallMessageSelection();

  assert.equal(continued.dataset.codeyLogicalTurn, "anchor");
  assert.equal(continued.classList.contains("codey-message-selected"), false);
  await runtime.window.__codeyDeleteSelectedMessages();
  const deletion = runtime.bridgeCalls.find(
    (call) => call.path === "/session/delete-messages",
  );
  assert.deepEqual(JSON.parse(JSON.stringify(deletion?.payload)), {
    sessionId: "session-1",
    messageIds: ["turn-offscreen-origin"],
  });
  assert.match(runtime.confirmations[0], /删除 1 轮对话/);
});

test("clears selection when a virtualized row is reused for another stable turn", () => {
  const runtime = loadInjection({ turnIds: [] });
  const row = new TreeElement({ "data-turn-key": "turn-before-reuse" });
  row.isConnected = true;
  runtime.window.__codeyInstallMessageSelection(row);
  row.classList.add("codey-message-selected");

  row.setAttribute("data-turn-key", "turn-after-reuse");
  runtime.window.__codeyInstallMessageSelection(row);

  assert.equal(row.dataset.codeyMessageId, "turn-after-reuse");
  assert.equal(row.classList.contains("codey-message-selected"), false);
});

test("sends the normalized rollout turn id to the delete bridge", async () => {
  const uiTurnKey = "history-content:turn:019ff498-5f1c-7452-aac5-88e4eb99e657";
  const runtime = loadInjection({
    turnIds: [uiTurnKey],
    selectedTurnIds: [uiTurnKey],
    codexSessionController: createRecoveryController([]),
    bridgeHandler: async (path) => (
      path === "/session/delete-messages"
        ? { status: "ok", deleted: 1 }
        : { status: "ok" }
    ),
  });

  await runtime.window.__codeyDeleteSelectedMessages();

  const deletion = runtime.bridgeCalls.find(
    (call) => call.path === "/session/delete-messages",
  );
  assert.deepEqual(JSON.parse(JSON.stringify(deletion?.payload)), {
    sessionId: "session-1",
    messageIds: ["019ff498-5f1c-7452-aac5-88e4eb99e657"],
  });
  assert.deepEqual(runtime.getVisibleTurnIds(), []);
});

test("rescans a direct turn boundary without enumerating its subtree", () => {
  const runtime = loadInjection({ turnIds: ["turn-direct"] });
  const row = runtime.getTurnRow();
  row.querySelectorAllCalls.length = 0;

  runtime.window.__codeyInstallMessageSelection(row);

  assert.equal(row.querySelectorAllCalls.includes("[data-turn-key]"), false);
});

test("installs independent selection on canonical sibling turns inside a generic wrapper", () => {
  const runtime = loadInjection({ turnIds: [] });
  const wrapper = new TreeElement({ "data-message-author-role": "assistant" });
  wrapper.isConnected = true;
  const first = wrapper.appendChild(new TreeElement({ "data-turn-key": "turn-first" }));
  const second = wrapper.appendChild(new TreeElement({ "data-turn-key": "turn-second" }));

  runtime.window.__codeyInstallMessageSelection(wrapper);

  assert.equal(wrapper.dataset.codeyMessageId, undefined);
  assert.equal(first.dataset.codeyMessageId, "turn-first");
  assert.equal(second.dataset.codeyMessageId, "turn-second");
});

test("keeps real user turns and post-completion background turns independent", () => {
  const runtime = loadInjection({ turnIds: [] });
  const wrapper = new TreeElement();
  wrapper.isConnected = true;
  const interruptedUserTurn = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-interrupted-user",
  }), {
    items: [{ type: "userMessage" }],
    status: "interrupted",
  }));
  const nextUserTurn = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-next-user",
  }), {
    items: [{ type: "userMessage" }, { type: "final_answer" }],
    status: "completed",
  }));
  const backgroundTurn = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-background",
  }), {
    items: [{ type: "commandExecution" }],
    status: "completed",
  }));

  runtime.window.__codeyInstallMessageSelection(wrapper);

  for (const row of [interruptedUserTurn, nextUserTurn, backgroundTurn]) {
    assert.equal(row.dataset.codeyLogicalTurn, "anchor");
    assert.equal(messageSelectButton(row).hidden, false);
  }
});

test("groups every adjacent userless segment whose predecessor was interrupted", () => {
  const runtime = loadInjection({ turnIds: [] });
  const wrapper = new TreeElement();
  wrapper.isConnected = true;
  const first = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-request",
  }), {
    items: [{ type: "userMessage" }],
    status: "interrupted",
  }));
  const second = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-resume-one",
  }), {
    items: [{ type: "commandExecution" }],
    status: "interrupted",
  }));
  const third = wrapper.appendChild(attachReactTurn(new TreeElement({
    "data-turn-key": "turn-resume-two",
  }), {
    items: [{ type: "final_answer" }],
    status: "completed",
  }));

  runtime.window.__codeyInstallMessageSelection(wrapper);

  assert.equal(first.dataset.codeyLogicalTurn, "anchor");
  assert.equal(second.dataset.codeyLogicalTurn, "continuation");
  assert.equal(third.dataset.codeyLogicalTurn, "continuation");
  assert.deepEqual(JSON.parse(first.dataset.codeyMessageIds), [
    "turn-request",
    "turn-resume-one",
    "turn-resume-two",
  ]);
});

test("does not install selection on nested canonical activity turns", () => {
  const runtime = loadInjection({ turnIds: [] });
  const outer = new TreeElement({ "data-turn-key": "turn-outer" });
  outer.isConnected = true;
  const activity = outer.appendChild(new TreeElement({ "data-turn-key": "turn-activity" }));

  runtime.window.__codeyInstallMessageSelection(outer);

  assert.equal(outer.dataset.codeyMessageId, "turn-outer");
  assert.equal(activity.dataset.codeyMessageId, undefined);
});

test("rescans every canonical sibling inside one newly added subtree", () => {
  const runtime = loadInjection({ turnIds: [] });
  const container = new TreeElement();
  container.isConnected = true;
  const wrapper = container.appendChild(new TreeElement());
  const first = wrapper.appendChild(new TreeElement({ "data-turn-key": "turn-new-first" }));
  const second = wrapper.appendChild(new TreeElement({ "data-turn-key": "turn-new-second" }));

  runtime.emitMutations([{
    type: "childList",
    target: container,
    addedNodes: [wrapper],
    removedNodes: [],
  }]);
  runtime.flushTimers();

  assert.equal(first.dataset.codeyMessageId, "turn-new-first");
  assert.equal(second.dataset.codeyMessageId, "turn-new-second");
});

test("installs selection only on canonical data-turn-key turn rows and ignores legacy non-turn-key wrappers", () => {
  const runtime = loadInjection({
    turnIds: ["turn-keyed"],
  });
  const canonicalRow = new FakeElement({
    "data-turn-key": "history-content:turn:react-turn",
    "data-testid": "conversation-turn",
  });
  const legacyNonTurnKeyRow = new FakeElement({
    "data-testid": "conversation-turn",
  });
  legacyNonTurnKeyRow.__reactFiber$test = {
    memoizedProps: {
      turn: { id: "history-content:turn:legacy-row" },
    },
    return: null,
  };
  runtime.appendExistingRow(canonicalRow);
  runtime.appendExistingRow(legacyNonTurnKeyRow);

  runtime.window.__codeyInstallMessageSelection();

  assert.equal(canonicalRow.dataset.codeyMessageId, "react-turn");
  assert.equal(legacyNonTurnKeyRow.dataset.codeyMessageId, undefined);
});

test("extracts message ids from React turn state when DOM attributes omit ids", () => {
  const runtime = loadInjection();
  const row = new FakeElement({
    "data-testid": "conversation-turn",
  });
  row.__reactFiber$test = {
    memoizedProps: {
      children: {
        props: {
          message: {
            id: "history-content:turn:react-message",
          },
        },
      },
    },
    return: null,
  };

  assert.equal(runtime.window.__codeyGetMessageId(row), "react-message");
});

test("prefers React turn ids over response object ids", () => {
  const runtime = loadInjection();
  const row = new FakeElement({
    "data-testid": "conversation-turn",
  });
  row.__reactFiber$test = {
    memoizedProps: {
      response: { id: "resp-wrong-layer" },
      turn: { id: "history-content:turn:turn-right-layer" },
    },
    return: null,
  };

  assert.equal(runtime.window.__codeyGetMessageId(row), "turn-right-layer");
});

test("syncs Codex sidebar titles to the notification backend", async () => {
  const runtime = loadInjection({ sessionTitle: "修复飞书会话标题" });
  await new Promise((resolve) => setImmediate(resolve));

  const titleSync = runtime.bridgeCalls.find((call) => call.path === "/session/titles");
  assert.deepEqual(JSON.parse(JSON.stringify(titleSync?.payload)), {
    titles: [{ sessionId: "session-1", title: "修复飞书会话标题" }],
  });

  runtime.window.__codeySyncSidebarTitles();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(
    runtime.bridgeCalls.filter((call) => call.path === "/session/titles").length,
    1,
  );
});

test("bounds long-lived sidebar title cache entries", () => {
  const runtime = loadInjection();
  const rows = Array.from({ length: 2_049 }, (_, index) => new FakeElement({
    "data-app-action-sidebar-thread-id": `cache-session-${index}`,
    "data-app-action-sidebar-thread-title": `Cache title ${index}`,
  }));
  const root = {
    querySelectorAll(selector) {
      return selector ===
        "[data-app-action-sidebar-thread-id][data-app-action-sidebar-thread-title]"
        ? rows
        : [];
    },
  };

  runtime.window.__codeySyncSidebarTitles(root);

  assert.equal(runtime.window.__codeyGetSessionTitle("cache-session-0"), "");
  assert.equal(
    runtime.window.__codeyGetSessionTitle("cache-session-2048"),
    "Cache title 2048",
  );
});

test("resolves a local project path from the current opaque project row id", () => {
  const runtime = loadInjection();
  const project = new FakeElement({
    "data-app-action-sidebar-project-id": "local-project-hash",
    "data-app-action-sidebar-project-row": "",
  });
  project.__reactFiber$test = {
    memoizedProps: {
      children: [{
        props: {
          group: {
            projectId: "local-project-hash",
            path: "/Users/test/workspace",
            projectKind: "local",
          },
        },
      }],
    },
    return: null,
  };

  assert.equal(
    runtime.window.__codeyProjectPathFromRow(project),
    "/Users/test/workspace",
  );
});

test("exports a session through ordered chunks and finalizes the transfer", async () => {
  const exported = Buffer.from("{\"format\":\"codey.session\",\"version\":1}");
  const chunkBytes = 11;
  const conversationId = "019f8339-ddc1-7652-8922-13e2b52d0d00";
  const written = [];
  const runtime = loadInjection({
    bridgeHandler: async (path, payload) => {
      if (path === "/session/export/start") {
        return {
          status: "ready",
          transferId: "export-transfer",
          filename: "session.codey-session.json",
          size: exported.length,
        };
      }
      if (path === "/session/export/chunk") {
        const bytes = exported.subarray(payload.offset, payload.offset + chunkBytes);
        const nextOffset = payload.offset + bytes.length;
        return {
          status: "ok",
          offset: payload.offset,
          nextOffset,
          data: bytes.toString("base64"),
          done: nextOffset === exported.length,
        };
      }
      if (path === "/session/export/finish") return { status: "ok" };
      return { status: "failed", message: `unexpected path: ${path}` };
    },
  });
  runtime.window.showSaveFilePicker = async () => ({
    createWritable: async () => ({
      abort: async () => {},
      close: async () => {},
      write: async (bytes) => written.push(Buffer.from(bytes)),
    }),
  });
  const thread = new FakeElement({
    "data-app-action-sidebar-thread-id": "local:client-new-thread:temporary-id",
  });
  thread.__reactFiber$test = {
    memoizedProps: {
      entry: { conversationId },
    },
    pendingProps: null,
    return: null,
  };
  const button = new FakeElement();

  await runtime.window.__codeyExportSession(thread, button);

  assert.equal(Buffer.concat(written).toString("utf8"), exported.toString("utf8"));
  assert.deepEqual(
    JSON.parse(JSON.stringify(
      runtime.bridgeCalls.find((call) => call.path === "/session/export/start")?.payload,
    )),
    { sessionId: conversationId },
  );
  assert.deepEqual(
    runtime.bridgeCalls
      .map((call) => call.path)
      .filter((path) => path.startsWith("/session/export/")),
    [
      "/session/export/start",
      "/session/export/chunk",
      "/session/export/chunk",
      "/session/export/chunk",
      "/session/export/chunk",
      "/session/export/finish",
    ],
  );
  assert.equal(button.disabled, false);
});

test("session export rejects empty or inconsistent chunks before writing", async () => {
  for (const data of ["", "eA=="]) {
    const written = [];
    let aborted = false;
    let reads = 0;
    const runtime = loadInjection({
      bridgeHandler: async (path) => {
        if (path === "/session/export/start") {
          return { status: "ready", transferId: "export", filename: "session.json", size: 2 };
        }
        if (path === "/session/export/chunk" && ++reads === 1) {
          return { status: "ok", offset: 0, nextOffset: 0, data, done: false };
        }
        return { status: "failed" };
      },
    });
    runtime.window.showSaveFilePicker = async () => ({
      createWritable: async () => ({
        abort: async () => { aborted = true; },
        write: async bytes => written.push(bytes),
      }),
    });
    const row = new FakeElement({ "data-app-action-sidebar-thread-id": "019f8339-ddc1-7652-8922-13e2b52d0d00" });
    await runtime.window.__codeyExportSession(row, new FakeElement());
    assert.equal(reads, 1);
    assert.deepEqual(written, []);
    assert.equal(aborted, true);
    assert.ok(runtime.bridgeCalls.some(call => call.path === "/session/export/abort"));
  }
});

test("session import reads the exact byte ranges and aborts a truncated slice", async () => {
  for (const truncate of [false, true]) {
    const chunks = [];
    const source = Buffer.from("abc中文");
    const runtime = loadInjection({
      bridgeHandler: async (path, payload) => {
        if (path === "/session/import/start") return { status: "ready", transferId: "t", chunkSize: 4, maxBytes: 120 };
        if (path === "/session/import/chunk") {
          const bytes = Buffer.from(payload.data, "base64");
          chunks.push(bytes);
          if (!bytes.length) return { status: "failed" };
          return { status: "ok", nextOffset: payload.offset + bytes.length };
        }
        return { status: "imported", sessionId: "saved" };
      },
      codexSignalDispatcher: async () => {},
    });
    await runtime.window.__codeyImportSessionFile("", {
      size: source.length,
      slice: (start, end) => ({
        arrayBuffer: async () => Uint8Array.from(truncate && start ? [] : source.subarray(start, end)).buffer,
      }),
    }, new FakeElement());
    const paths = runtime.bridgeCalls.map(call => call.path);
    assert.equal(paths.includes("/session/import/abort"), truncate);
    assert.equal(paths.includes("/session/import/finish"), !truncate);
    assert.deepEqual(chunks.map(chunk => chunk.length), truncate ? [4] : [4, 4, 1]);
    if (!truncate) assert.deepEqual(Buffer.concat(chunks), source);
  }
});

test("refreshes Codex recent sessions after importing instead of reloading", async () => {
  let refreshCount = 0;
  const runtime = loadInjection({
    bridgeHandler: async (path, payload) => {
      if (path === "/session/import/start") {
        return {
          status: "ready",
          transferId: "transfer-1",
          chunkSize: 1024,
          maxBytes: 1024 * 1024,
        };
      }
      if (path === "/session/import/chunk") {
        return {
          status: "ok",
          nextOffset: payload.offset + Buffer.from(payload.data, "base64").length,
        };
      }
      if (path === "/session/import/finish") {
        return {
          status: "imported",
          sessionId: "imported-session",
          message: "会话数据已导入",
        };
      }
      return { status: "ok" };
    },
    codexSessionController: {
      kind: "manager",
      refreshRecentConversations: async () => {
        refreshCount += 1;
      },
    },
  });
  const button = new FakeElement();

  await runtime.window.__codeyImportSessionFile(
    "/Users/test/workspace",
    { text: async () => "{\"format\":\"codey.session\"}" },
    button,
  );

  assert.equal(refreshCount, 1);
  const chunkCall = runtime.bridgeCalls.find((call) => call.path === "/session/import/chunk");
  assert.equal(Buffer.from(chunkCall?.payload.data, "base64").toString("utf8"), "{\"format\":\"codey.session\"}");
  const finishCall = runtime.bridgeCalls.find((call) => call.path === "/session/import/finish");
  assert.deepEqual(JSON.parse(JSON.stringify(finishCall?.payload)), {
    transferId: "transfer-1",
    projectPath: "/Users/test/workspace",
  });
  assert.equal(runtime.getReloadCount(), 0);
  assert.equal(button.disabled, false);
});

test("imports from the tasks header using the project stored in the file", async () => {
  const runtime = loadInjection({
    bridgeHandler: async (path, payload) => {
      if (path === "/session/import/start") {
        return {
          status: "ready",
          transferId: "transfer-2",
          chunkSize: 1024,
          maxBytes: 1024 * 1024,
        };
      }
      if (path === "/session/import/chunk") {
        return {
          status: "ok",
          nextOffset: payload.offset + Buffer.from(payload.data, "base64").length,
        };
      }
      if (path === "/session/import/finish") {
        return {
          status: "imported",
          sessionId: "imported-session",
          projectPath: "/Users/test/task-project",
          message: "会话数据已导入",
        };
      }
      return { status: "ok" };
    },
    codexSignalDispatcher: async () => {},
  });
  const button = new FakeElement();

  await runtime.window.__codeyImportSessionFile(
    "",
    { text: async () => "{\"format\":\"codey.session\"}" },
    button,
  );

  const finishCall = runtime.bridgeCalls.find((call) => call.path === "/session/import/finish");
  assert.deepEqual(JSON.parse(JSON.stringify(finishCall?.payload)), {
    transferId: "transfer-2",
    projectPath: "",
  });
  assert.equal(button.disabled, false);
});

// Codex 26.1027+ keeps AppServerManager in the desktop host. Its RPC stub is a
// callable proxy: every property looks callable, only the prototype is real.
function fakeRpcStub(handlers) {
  const proto = Object.create(Function.prototype, {
    dup: { value() { return this; } },
    onRpcBroken: { value() {} },
  });
  const target = Object.setPrototypeOf(function stub() {}, proto);
  return new Proxy(target, {
    get: (stubTarget, key) => (Object.hasOwn(handlers, key) ? handlers[key] : Reflect.get(stubTarget, key)),
  });
}

function loadHostedManagerInjection(handlers, options = {}) {
  const runtime = loadInjection({ initialSessionId: "", ...options });
  const connection = { kind: "signal-family" };
  const account = { kind: "signal-family" };
  const calls = [];
  const rpcHandlers = Object.fromEntries(Object.entries(handlers).map(([name, handler]) => [name, (...args) => {
    calls.push([name, ...args]);
    return Promise.resolve().then(() => handler(...args));
  }]));
  let current = { status: "ready", client: { hostId: "local", rpc: fakeRpcStub(rpcHandlers) } };
  const scope = {
    query: null,
    node: { familyBindings: new Map([[account, new Map([["local", {}]])], [connection, new Map([["local", {}]])]]) },
    chain: new Map(),
    get(family, hostId) {
      assert.equal(hostId, "local");
      if (family === account) return { hostId, rpc: fakeRpcStub({}) };
      assert.equal(family, connection);
      return current;
    },
    set() { throw Error("discovery must not change signals"); },
    watch() { throw Error("discovery must not create RPC watchers"); },
    when() {},
  };
  runtime.document.body.__reactFiber$hosted = { memoizedState: { scope }, return: null };
  runtime.document.scripts.push({ src: "app://-/assets/app-initial-hosted.js" });
  let imports = 0;
  runtime.window.__codeyImportCodexAsset = async () => {
    imports += 1;
    return {};
  };
  return {
    ...runtime,
    calls,
    imports: () => imports,
    setConnection: (value) => { current = value; },
  };
}

test("hosted AppServerManager serves MCP reload, usage, and refresh through its RPC stub", async () => {
  const runtime = loadHostedManagerInjection({
    sendRequest: (method) => ({ method }),
    refreshRecentConversations: () => undefined,
  });
  assert.equal((await runtime.window.__codeyReloadMcpServers()).ok, true);
  assert.deepEqual(await runtime.window.__codeyReadAccountRateLimits(), { method: "account/rateLimits/read" });
  const refresh = await runtime.window.__codeyLoadCodexSessionController({ feature: "refresh" });
  await refresh.refreshRecentConversations();
  assert.deepEqual(JSON.parse(JSON.stringify(runtime.calls)), [
    ["sendRequest", "config/mcpServer/reload", {}],
    ["sendRequest", "account/rateLimits/read"],
    ["refreshRecentConversations"],
  ]);
  assert.equal(runtime.window.__codeyPageCapabilities.mcpReload.status, "available");
  assert.equal(runtime.imports(), 0, "a hosted manager needs no asset imports");

  // A host reconnect replaces the stub; calls follow the current connection.
  const replaced = [];
  runtime.setConnection({ status: "ready", client: { hostId: "local", rpc: fakeRpcStub({ sendRequest: (method) => replaced.push(method) }) } });
  await runtime.window.__codeyReloadMcpServers();
  assert.deepEqual(replaced, ["config/mcpServer/reload"]);
  runtime.setConnection({ status: "disconnected", client: null });
  await assert.rejects(runtime.window.__codeyReloadMcpServers(), /宿主会话接口未连接/);
});

function hostedReconcileHandlers(overrides = {}) {
  const state = { execution: { inProgress: true, activeTurnId: "turn-1" }, status: "idle", unsubscribed: false };
  const handlers = {
    getThreadExecutionState: () => state.execution,
    getStreamRole: () => { assert.fail("Codex 26.1120 removed getStreamRole"); },
    sendRequest: (method, params) => {
      assert.equal(method, "thread/read");
      assert.deepEqual({ ...params }, { threadId: "thread-1", includeTurns: false });
      return { thread: { status: typeof state.status === "function" ? state.status() : { type: state.status } } };
    },
    getConversationCwd: () => "/repo",
    unsubscribeInactiveConversation: () => {
      state.unsubscribed = true;
      state.execution = { inProgress: false, activeTurnId: "turn-1" };
    },
    resumeConversation: () => {},
    ...overrides,
  };
  return { state, handlers };
}

async function runHostedReconcile(runtime) {
  const controller = await runtime.window.__codeyLoadCodexSessionController({ feature: "reconcile" });
  const pending = controller.reconcileCompletedConversation({
    conversationId: "thread-1",
    model: null,
    workspaceRoots: [],
  });
  for (let round = 0; round < 4; round += 1) {
    await flushMicrotasks();
    runtime.flushTimers();
  }
  return pending;
}

test("hosted completion reconcile confirms idle twice, then unsubscribes and resumes the thread", async () => {
  const { handlers } = hostedReconcileHandlers();
  const runtime = loadHostedManagerInjection(handlers);
  assert.equal(await runHostedReconcile(runtime), true);
  const names = runtime.calls.map(([name]) => name);
  assert.ok(!names.includes("getStreamRole"), "must not call removed getStreamRole");
  assert.ok(names.indexOf("unsubscribeInactiveConversation") < names.indexOf("resumeConversation"));
  assert.equal(names.at(-1), "getThreadExecutionState", "the result reflects the resumed state");
  assert.equal(names.filter((name) => name === "sendRequest").length, 2, "native status is read twice");
  const resume = runtime.calls.find(([name]) => name === "resumeConversation")[1];
  assert.deepEqual({ ...resume, workspaceRoots: [...resume.workspaceRoots] }, {
    conversationId: "thread-1",
    model: null,
    workspaceRoots: ["/repo"],
  });
  assert.equal(runtime.window.__codeyPageCapabilities.reconcile.status, "available");
});

test("hosted completion reconcile leaves live, pending, changing, and unowned threads alone", async () => {
  let reads = 0;
  for (const [label, setup] of [
    ["still running", ({ state }) => { state.status = "active"; }],
    ["pending submission has no turn id", ({ state }) => { state.execution = { inProgress: true, activeTurnId: null }; }],
    ["status changes between reads", ({ state }) => {
      state.status = () => ({ type: reads++ === 0 ? "idle" : "active" });
    }],
    ["new turn between reads", ({ state, handlers }) => {
      let executions = 0;
      handlers.getThreadExecutionState = () => ({ inProgress: true, activeTurnId: executions++ === 0 ? "turn-1" : "turn-2" });
      void state;
    }],
    ["host skips the unsubscribe", ({ handlers }) => {
      handlers.unsubscribeInactiveConversation = () => {};
    }],
  ]) {
    reads = 0;
    const fixture = hostedReconcileHandlers();
    setup(fixture);
    const runtime = loadHostedManagerInjection(fixture.handlers);
    assert.equal(await runHostedReconcile(runtime), false, label);
    const names = runtime.calls.map(([name]) => name);
    assert.ok(!names.includes("resumeConversation"), `${label}: no resume`);
    if (label !== "host skips the unsubscribe") {
      assert.ok(!names.includes("unsubscribeInactiveConversation"), `${label}: no unsubscribe`);
    }
  }
});

function hostedDeletionHandlers(overrides = {}) {
  const state = { execution: { inProgress: false, activeTurnId: null } };
  const handlers = {
    getThreadExecutionState: () => state.execution,
    getStreamRole: () => { assert.fail("Codex 26.1120 removed getStreamRole"); },
    unsubscribeInactiveConversation: () => {},
    sendRequest: (method, params) => {
      assert.equal(method, "thread/unsubscribe");
      assert.deepEqual({ ...params }, { threadId: "thread-1" });
      return { status: "unsubscribed" };
    },
    getConversationCwd: () => "/repo",
    resumeConversation: () => ({ status: "ready" }),
    discardConversationFromCache: () => {},
    refreshRecentConversations: () => {},
    ...overrides,
  };
  return { state, handlers };
}

test("hosted message deletion releases the thread before files change and reloads the rewritten history afterwards", async () => {
  const { handlers } = hostedDeletionHandlers();
  const runtime = loadHostedManagerInjection(handlers);
  const controller = await runtime.window.__codeyLoadCodexSessionController({ feature: "deleteMessages" });
  await controller.prepareMessageDeletion("thread-1");
  // The host call updates its own state; the direct call covers streams it skips.
  assert.deepEqual(runtime.calls.map(([name, arg]) => name === "sendRequest" ? arg : name), [
    "getThreadExecutionState", "unsubscribeInactiveConversation", "thread/unsubscribe", "getConversationCwd",
  ]);
  runtime.calls.length = 0;
  // Read the workspace before eviction removes its store entry, then explicitly
  // resume from the rewritten rollout instead of relying on a view rerender.
  await controller.finishMessageDeletion("thread-1", ["turn-1"]);
  assert.deepEqual(runtime.calls.map(([name, arg]) => [name, name === "resumeConversation"
    ? { ...arg, workspaceRoots: [...arg.workspaceRoots] } : arg]), [
    ["discardConversationFromCache", "thread-1"],
    ["resumeConversation", {
      conversationId: "thread-1", model: null, reasoningEffort: null, workspaceRoots: ["/repo"],
    }],
    ["refreshRecentConversations", undefined],
  ]);
  runtime.calls.length = 0;
  // A failed delete changes no files; restore the stream without dropping the view.
  await controller.finishMessageDeletion("thread-1", []);
  assert.ok(!runtime.calls.some(([name]) => name === "discardConversationFromCache"));
  const resume = runtime.calls.find(([name]) => name === "resumeConversation")[1];
  assert.deepEqual({ ...resume, workspaceRoots: [...resume.workspaceRoots] }, {
    conversationId: "thread-1", model: null, reasoningEffort: null, workspaceRoots: ["/repo"],
  });
  assert.equal(runtime.window.__codeyPageCapabilities.deleteMessages.status, "available");
});

test("hosted deletion waits for resumed history and reports a failed resume", async () => {
  let finishResume;
  const fixture = hostedDeletionHandlers({
    resumeConversation: () => new Promise((resolve) => { finishResume = resolve; }),
  });
  const runtime = loadHostedManagerInjection(fixture.handlers);
  const controller = await runtime.window.__codeyLoadCodexSessionController({ feature: "deleteMessages" });
  let finished = false;
  const pending = controller.finishMessageDeletion("thread-1", ["turn-1"]).then(() => { finished = true; });
  await flushMicrotasks();
  assert.equal(typeof finishResume, "function");
  assert.equal(finished, false);
  assert.ok(!runtime.calls.some(([name]) => name === "refreshRecentConversations"));
  finishResume({ status: "ready" });
  await pending;
  assert.equal(finished, true);
  assert.equal(runtime.calls.at(-1)[0], "refreshRecentConversations");

  const failed = loadHostedManagerInjection(hostedDeletionHandlers({
    resumeConversation: () => ({ status: "not-ready", reason: "inactive-window" }),
  }).handlers);
  const failedController = await failed.window.__codeyLoadCodexSessionController({ feature: "deleteMessages" });
  await assert.rejects(failedController.finishMessageDeletion("thread-1", ["turn-1"]), /无法重新载入/);
  assert.ok(!failed.calls.some(([name]) => name === "refreshRecentConversations"));
});

test("hosted message deletion leaves running and unloaded threads untouched", async () => {
  for (const [label, setup, pattern] of [
    ["running", ({ state }) => { state.execution = { inProgress: true, activeTurnId: "turn-1" }; }, /仍在运行/],
    ["not loaded", ({ state }) => { state.execution = null; }, /尚未加载/],
  ]) {
    const fixture = hostedDeletionHandlers();
    setup(fixture);
    const runtime = loadHostedManagerInjection(fixture.handlers);
    const controller = await runtime.window.__codeyLoadCodexSessionController({ feature: "deleteMessages" });
    await assert.rejects(controller.prepareMessageDeletion("thread-1"), pattern, label);
    assert.ok(!runtime.calls.some(([name]) => name === "unsubscribeInactiveConversation" || name === "sendRequest"), label);
  }
  const notReady = hostedDeletionHandlers({ resumeConversation: () => ({ status: "not-ready", reason: "inactive-window" }) });
  const notReadyRuntime = loadHostedManagerInjection(notReady.handlers);
  const notReadyController = await notReadyRuntime.window.__codeyLoadCodexSessionController({ feature: "deleteMessages" });
  await assert.rejects(notReadyController.finishMessageDeletion("thread-1", []), /无法重新载入/);
});

test("a reinjected script replaces a cached hosted adapter that lacks deletion", async () => {
  const { handlers } = hostedDeletionHandlers();
  const runtime = loadHostedManagerInjection(handlers);
  runtime.window.__codeyCodexSessionController = { kind: "manager", manager: { codeyHostedAppServerManager: true, sendRequest() {} } };
  const controller = await runtime.window.__codeyLoadCodexSessionController({ feature: "deleteMessages" });
  assert.equal(typeof controller.prepareMessageDeletion, "function");
});

test("hosted deletion starts the cwd lookup before waiting for file deletion", async () => {
  let releaseCwd;
  let deleteCalls = 0;
  const { handlers } = hostedDeletionHandlers({
    getConversationCwd: () => new Promise((resolve) => { releaseCwd = resolve; }),
  });
  const runtime = loadHostedManagerInjection(handlers, {
    turnIds: ["turn-1"],
    selectedTurnIds: ["turn-1"],
    bridgeHandler: async (path) => {
      if (path === "/session/delete-messages") deleteCalls += 1;
      return { status: "ok", deleted: 1 };
    },
  });
  runtime.setSessionId("thread-1");
  await runtime.window.__codeyLoadCodexSessionController({ feature: "deleteMessages" });
  const pending = runtime.window.__codeyDeleteSelectedMessages();
  for (let index = 0; index < 5; index += 1) await flushMicrotasks();
  assert.equal(deleteCalls, 1);
  assert.equal(typeof releaseCwd, "function");
  releaseCwd("/repo");
  await pending;
  assert.deepEqual(runtime.alerts, []);
});

test("prefetched cwd failures surface during the restore step", async () => {
  let rejectCwd;
  let deleteCalls = 0;
  const { handlers } = hostedDeletionHandlers({
    getConversationCwd: () => new Promise((resolve, reject) => {
      void resolve;
      rejectCwd = reject;
    }),
  });
  const runtime = loadHostedManagerInjection(handlers, {
    turnIds: ["turn-1"],
    selectedTurnIds: ["turn-1"],
    bridgeHandler: async (path) => {
      if (path === "/session/delete-messages") deleteCalls += 1;
      return { status: "ok", deleted: 1 };
    },
  });
  runtime.setSessionId("thread-1");
  await runtime.window.__codeyLoadCodexSessionController({ feature: "deleteMessages" });
  const pending = runtime.window.__codeyDeleteSelectedMessages();
  for (let index = 0; index < 5; index += 1) await flushMicrotasks();
  assert.equal(deleteCalls, 1);
  assert.equal(typeof rejectCwd, "function");
  rejectCwd(new Error("cwd lookup failed"));
  await pending;
  assert.match(runtime.alerts[0], /cwd lookup failed/);
});

test("hosted deletion hides the deleted turns at once and reloads the conversation behind them", async () => {
  const events = [];
  const { handlers } = hostedDeletionHandlers({
    sendRequest: () => { events.push("unsubscribe"); return { status: "unsubscribed" }; },
    discardConversationFromCache: (id) => { events.push(`discard:${id}`); },
    resumeConversation: () => { events.push("resume"); return { status: "ready" }; },
    refreshRecentConversations: () => { events.push("refresh"); },
  });
  const runtime = loadHostedManagerInjection(handlers, {
    turnIds: ["turn-1", "turn-2"],
    selectedTurnIds: ["turn-1"],
    bridgeHandler: async (path) => {
      if (path !== "/session/delete-messages") return { status: "ok" };
      events.push("persist");
      return { status: "ok", deleted: 1 };
    },
  });
  runtime.setSessionId("session-1");
  const controller = await runtime.window.__codeyLoadCodexSessionController({ feature: "deleteMessages" });
  assert.equal(controller.reloadsConversationAfterDeletion, true);
  await runtime.window.__codeyDeleteSelectedMessages();
  assert.deepEqual(events, ["unsubscribe", "persist", "discard:session-1", "resume", "refresh"]);
  // Until the host reloads, the stale row stays hidden instead of reappearing.
  assert.equal(runtime.getTurnRow(0).dataset.codeyHardDeleted, "true");
  assert.equal(runtime.getTurnRow(1).dataset.codeyHardDeleted, undefined);
  assert.deepEqual(runtime.alerts, []);
  assert.equal(runtime.getReloadCount(), 0);
});

test("hosted deletion recovers when rpc() disconnects during cwd prefetch after unsubscribe", async () => {
  const calls = [];
  const clients = new Map();
  const first = fakeRpcStub({
    getThreadExecutionState: () => ({ inProgress: false }),
    unsubscribeInactiveConversation: () => {},
    sendRequest: (method) => {
      calls.push(method);
      clients.delete("local");
      return { status: "unsubscribed" };
    },
  });
  const second = fakeRpcStub({
    getConversationCwd: (id) => { calls.push(`cwd:${id}`); return "/tmp/project"; },
    discardConversationFromCache: (id) => calls.push(`discard:${id}`),
    resumeConversation: ({ workspaceRoots }) => {
      calls.push(`resume:${workspaceRoots.join(",")}`);
      return { status: "ready" };
    },
    refreshRecentConversations: () => calls.push("refresh"),
  });
  clients.set("local", first);
  const runtime = loadInjection({
    turnIds: ["turn-1"],
    selectedTurnIds: ["turn-1"],
    bridgeHandler: async (path) => {
      if (path === "/session/delete-messages") {
        assert.equal(clients.has("local"), false);
        calls.push("persist");
        clients.set("local", second);
      }
      return { status: "ok", deleted: 1 };
    },
  });
  runtime.window.__codeyAppServerRequestClients = clients;
  await runtime.window.__codeyLoadCodexSessionController({ feature: "deleteMessages" });
  await runtime.window.__codeyDeleteSelectedMessages();
  assert.deepEqual(runtime.alerts, []);
  assert.deepEqual(calls, [
    "thread/unsubscribe", "persist", "cwd:session-1", "discard:session-1", "resume:/tmp/project", "refresh",
  ]);
});

test("hosted deletion with deferred refresh resolves before refresh and toasts on async rejection", async () => {
  let rejectRefresh;
  const { handlers } = hostedDeletionHandlers({
    sendRequest: () => ({ status: "unsubscribed" }),
    discardConversationFromCache: () => {},
    resumeConversation: () => ({ status: "ready" }),
    refreshRecentConversations: () => new Promise((_, reject) => { rejectRefresh = reject; }),
  });
  const runtime = loadHostedManagerInjection(handlers, {
    turnIds: ["turn-1"],
    selectedTurnIds: ["turn-1"],
    bridgeHandler: async () => ({ status: "ok", deleted: 1 }),
  });
  const toasts = [];
  runtime.window.__codeyShowRuntimeToast = (message, tone) => toasts.push({ message, tone });
  runtime.setSessionId("session-1");
  await runtime.window.__codeyLoadCodexSessionController({ feature: "deleteMessages" });
  await runtime.window.__codeyDeleteSelectedMessages();
  assert.equal(typeof rejectRefresh, "function");
  rejectRefresh(new Error("refresh boom"));
  for (let i = 0; i < 6; i += 1) await flushMicrotasks();
  assert.deepEqual(runtime.alerts, []);
  assert.equal(toasts.at(-1).tone, "error");
  assert.match(toasts.at(-1).message, /会话列表刷新失败.*refresh boom/);
});

async function checkReloadMask(frameDelay) {
  const start = source.indexOf("const createConversationReloadMask = () => {");
  const end = source.indexOf("const logicalAnchorForMessageRow =", start);
  assert.ok(start > 0 && end > start);
  const fnSource = source.slice(start, end);

  let now = 0;
  let observerCb = null;
  let disconnected = false;
  let canceledRafs = 0;
  const timers = new Map();
  let nextId = 1;
  class MockHTMLElement {}
  const row = {
    getAttribute: (name) => (name === "data-turn-key" ? "turn-2" : null),
    getBoundingClientRect: () => ({ top: 150 }),
  };
  const live = Object.assign(new MockHTMLElement(), {
    scrollTop: 50,
    scrollHeight: 800,
    children: [],
    style: {},
    parentElement: { isConnected: true, appendChild() {} },
    querySelector: () => row,
    querySelectorAll: () => [row],
    getBoundingClientRect: () => ({ top: 20, left: 0, width: 400, height: 600 }),
    cloneNode: () => ({
      style: {},
      children: [],
      attributes: [],
      querySelectorAll: () => [],
      setAttribute() {},
      removeAttribute() {},
      remove() {},
      getBoundingClientRect: () => ({ top: 20, left: 0, width: 400, height: 600 }),
    }),
  });
  const context = vm.createContext({
    disposed: false,
    HTMLElement: MockHTMLElement,
    reloadMaskAttribute: "data-codey-reload-mask",
    conversationTurnSelector: "[data-turn-key]",
    opaqueBackgroundColor: () => "#ffffff",
    firstVisibleTurnAnchor: () => ({ key: "turn-2", offset: 100 }),
    reloadMaskStrippedAttribute: () => false,
    performance: { now: () => now },
    MutationObserver: class {
      constructor(cb) { observerCb = cb; }
      observe() {}
      disconnect() { disconnected = true; }
    },
    document: {
      body: { isConnected: true, appendChild() {} },
      querySelector: () => live,
      createElement: () => ({ style: {}, setAttribute() {}, remove() {}, cloneNode() { return { style: {}, setAttribute() {}, remove() {} }; } }),
    },
    window: {
      setTimeout: (cb, ms) => {
        const id = nextId++;
        timers.set(id, { cb, at: now + ms });
        return id;
      },
      clearTimeout: (id) => timers.delete(id),
      requestAnimationFrame: frameDelay == null ? undefined : (cb) => {
        const id = nextId++;
        timers.set(id, { cb: () => cb(now), at: now + frameDelay });
        return id;
      },
      cancelAnimationFrame: (id) => {
        if (timers.delete(id)) canceledRafs += 1;
      },
    },
  });
  const createMask = vm.runInContext(`(${fnSource.replace(/^const createConversationReloadMask = /, "").replace(/;\s*$/, "")})`, context);
  const mask = createMask();
  assert.ok(mask);
  let done = false;
  const settling = mask.settle().then(() => { done = true; });
  // Trigger an unrelated mutation at t=1ms; mask must NOT settle early.
  now = 1;
  observerCb?.();
  for (let i = 0; i < 4; i += 1) await flushMicrotasks();
  assert.equal(done, false);

  while (!done && now < 1000) {
    const next = [...timers.entries()].sort((a, b) => a[1].at - b[1].at)[0];
    if (!next) break;
    timers.delete(next[0]);
    now = next[1].at;
    next[1].cb();
    for (let i = 0; i < 4; i += 1) await flushMicrotasks();
  }
  assert.equal(done, true);
  assert.ok(now >= 150, `expected settle to wait >=150ms, got ${now}ms`);
  assert.equal(disconnected, true);
  assert.equal(live.scrollTop, 80, "恢复滚动位置应补偿行位置的 30px 变化");
  assert.equal(timers.size, 0, "结束后必须清除所有定时器及动画帧");
  assert.equal(canceledRafs, frameDelay > 120 ? 2 : 0);
  await settling;
}

test("createConversationReloadMask waits past minSettleMs and ignores unrelated early mutations", () =>
  checkReloadMask(16));

test("the reload mask restores the scroll anchor even when animation frames are throttled or absent", async () => {
  await checkReloadMask(500);
  await checkReloadMask(null);
});

test("hosted RPC stub registered on __codeyAppServerRequestClients bypasses React fiber discovery and follows reconnects", async () => {
  const firstCalls = [];
  const secondCalls = [];
  const runtime = loadInjection({ initialSessionId: "" });
  const firstStub = fakeRpcStub({
    getThreadExecutionState: (id) => {
      firstCalls.push(["getThreadExecutionState", id]);
      return { inProgress: false, activeTurnId: null };
    },
    unsubscribeInactiveConversation: (id) => { firstCalls.push(["unsubscribeInactiveConversation", id]); },
    sendRequest: (method, params) => {
      firstCalls.push(["sendRequest", method, params]);
      return { status: "unsubscribed" };
    },
    refreshRecentConversations: () => { firstCalls.push(["refreshRecentConversations"]); },
  });
  const secondStub = fakeRpcStub({
    refreshRecentConversations: () => { secondCalls.push(["refreshRecentConversations"]); },
  });
  runtime.window.__codeyAppServerRequestClients = new Map([["local", firstStub]]);

  const deletionController = await runtime.window.__codeyLoadCodexSessionController({ feature: "deleteMessages" });
  const reconcileController = await runtime.window.__codeyLoadCodexSessionController({ feature: "reconcile" });
  const refreshController = await runtime.window.__codeyLoadCodexSessionController({ feature: "refresh" });
  assert.equal(deletionController.manager, reconcileController.manager);
  assert.equal(deletionController.manager, refreshController.manager);
  assert.equal(deletionController.reloadsConversationAfterDeletion, true);

  await deletionController.prepareMessageDeletion("thread-fast");
  await refreshController.refreshRecentConversations();
  assert.deepEqual(
    firstCalls.map(([name, arg]) => [name, arg]),
    [
      ["getThreadExecutionState", "thread-fast"],
      ["unsubscribeInactiveConversation", "thread-fast"],
      ["sendRequest", "thread/unsubscribe"],
      ["refreshRecentConversations", undefined],
    ],
  );

  runtime.window.__codeyAppServerRequestClients.set("local", secondStub);
  await refreshController.refreshRecentConversations();
  assert.deepEqual(secondCalls, [["refreshRecentConversations"]]);

  runtime.window.__codeyAppServerRequestClients.delete("local");
  await assert.rejects(refreshController.refreshRecentConversations(), /宿主会话接口未连接/);
  // Deleting "local" invalidates the cached request-clients hosted proxy so discovery does not keep reusing a dead handle.
  await assert.rejects(
    runtime.window.__codeyLoadCodexSessionController({ feature: "refresh" }),
    { code: "codey_capability_unavailable" },
  );
});

test("hosted account/rateLimits/read rejection propagates after one RPC without falling back to controller discovery", async () => {
  const runtime = loadInjection({ initialSessionId: "" });
  runtime.window.__codeyAppServerManagerHosted = true;
  let calls = 0;
  let disposed = 0;
  runtime.window.__codeyAppServerRequestClients = new Map([
    ["local", {
      sendRequest(method) {
        if (method === "account/rateLimits/read") calls += 1;
        const pending = Promise.reject(new Error("401 unauthorized"));
        pending[runtime.disposeSymbol] = () => { disposed += 1; };
        return pending;
      },
    }],
  ]);
  await assert.rejects(runtime.window.__codeyReadAccountRateLimits(), /401 unauthorized/);
  assert.equal(calls, 1, "hosted rate limit rejection must not resend via controller fallback");
  assert.equal(disposed, 1, "rejected RpcPromise handle must be disposed");
});
