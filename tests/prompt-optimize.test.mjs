import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

import { FakeElementCore } from "./helpers/fake-element.mjs";

const source = readFileSync(
  new URL("../public/prompt-optimize.js", import.meta.url),
  "utf8",
);

class FakeElement extends FakeElementCore {
  constructor(tagName = "div", { visible = true, rect = null } = {}) {
    super(tagName);
    this.visible = visible;
    this.value = "";
    this.innerText = "";
    this.disabled = false;
    this.isContentEditable = false;
    this.readOnly = false;
    this.offsetWidth = 0;
    this.rect = rect;
  }

  closest(selector) {
    const selectors = String(selector)
      .split(",")
      .map((value) => value.trim())
      .filter(Boolean);
    let element = this;
    while (element) {
      const matches = selectors.some((candidate) => {
        if (candidate.startsWith("#")) {
          return element.id === candidate.slice(1);
        }
        if (candidate.startsWith(".")) {
          const dotMatch = candidate.match(/^\.([A-Za-z0-9_-]+)(.*)$/);
          if (!dotMatch || !element.classList.contains(dotMatch[1])) {
            return false;
          }
          if (!dotMatch[2]) return true;
          candidate = dotMatch[2];
        }
        const attribute = candidate.match(
          /^\[([^=\]]+)(?:=['"]?([^'"\]]+)['"]?)?\]$/,
        );
        if (attribute) {
          const actual = element.getAttribute(attribute[1]);
          return attribute[2] === undefined
            ? actual !== null
            : actual === attribute[2];
        }
        return element.tagName === candidate.toUpperCase();
      });
      if (matches) return element;
      element = element.parentElement;
    }
    return null;
  }

  querySelectorAll() {
    return [];
  }

  getBoundingClientRect() {
    if (activeGeometryCounter) activeGeometryCounter.count += 1;
    if (this.visible && this.rect) return { ...this.rect };
    return this.visible
      ? {
          bottom: 300,
          height: 120,
          left: 100,
          right: 800,
          top: 160,
          width: 700,
        }
      : { bottom: 0, height: 0, left: 0, right: 0, top: 0, width: 0 };
  }

  setAttribute(name, value) {
    super.setAttribute(name, value);
    if (name === "contenteditable") {
      this.isContentEditable = String(value) === "true";
    }
  }
}

let latestMutationObserver = null;
let activeGeometryCounter = null;

class FakeMutationObserver {
  constructor(callback) {
    this.callback = callback;
    this.observed = false;
    this.options = null;
    this.observeCalls = 0;
    this.disconnectCalls = 0;
    latestMutationObserver = this;
  }

  observe(_target, options = {}) {
    this.observed = true;
    this.options = options;
    this.observeCalls += 1;
  }

  disconnect() {
    this.observed = false;
    this.disconnectCalls += 1;
  }
}

class FakeEvent {
  constructor(type, init = {}) {
    this.type = type;
    this.bubbles = init.bubbles ?? false;
    this.target = null;
  }
}

let activeClock = null;
const flush = (ms = 40) => (activeClock ? activeClock.advance(ms) : Promise.resolve());

const createEnvironment = (options = {}) => {
  const calls = [];
  const inputEvents = [];
  const documentListeners = new Map();
  const windowListeners = new Map();
  const statusEvents = [];
  let config = {
    promptOptimization: {
      enabled: options.enabled ?? true,
      apiKeyConfigured: options.apiKeyConfigured ?? true,
      mode: options.mode ?? "manual",
    },
  };
  let composerQueryCount = 0;
  const optimizeResult = options.optimizeResult ?? {
    optimized: "优化后的提示词",
  };

  const documentElement = new FakeElement("html");
  const body = new FakeElement("body");
  const anchor = new FakeElement("div");
  anchor.setAttribute(
    "data-above-composer-conversation-id",
    options.conversationId ?? "conversation-1",
  );
  const scope = new FakeElement("div");
  const textarea = new FakeElement("div");
  textarea.setAttribute("class", "ProseMirror");
  textarea.setAttribute("contenteditable", "true");
  textarea.setAttribute("role", "textbox");
  textarea.innerText = options.initialText ?? "";
  if (options.pmViewDesc) {
    textarea.pmViewDesc = options.pmViewDesc;
  }
  const newChatInput = new FakeElement("div");
  newChatInput.setAttribute("class", "ProseMirror");
  newChatInput.setAttribute("contenteditable", "true");
  newChatInput.setAttribute("role", "textbox");
  newChatInput.innerText = options.newChatInitialText ?? "";
  const composerInnerControl = new FakeElement("button", {
    rect: {
      bottom: 290,
      height: 30,
      left: 650,
      right: 790,
      top: 260,
      width: 140,
    },
  });
  composerInnerControl.textContent = "model-2026 链接";
  composerInnerControl.setAttribute("aria-haspopup", "menu");
  const toolbar = new FakeElement("div");
  const accessButton = new FakeElement("button", {
    rect: {
      bottom: 290,
      height: 36,
      left: 120,
      right: 240,
      top: 254,
      width: 120,
    },
  });
  accessButton.textContent = "完全访问";
  const modelButton = new FakeElement("button", {
    rect: {
      bottom: 290,
      height: 36,
      left: 560,
      right: 720,
      top: 254,
      width: 160,
    },
  });
  modelButton.textContent = "5.6 Sol 极高";
  modelButton.setAttribute("aria-haspopup", "menu");
  const microphoneButton = new FakeElement("button", {
    rect: {
      bottom: 290,
      height: 36,
      left: 730,
      right: 766,
      top: 254,
      width: 36,
    },
  });
  const sendButton = new FakeElement("button", {
    rect: {
      bottom: 290,
      height: 36,
      left: 776,
      right: 812,
      top: 254,
      width: 36,
    },
  });
  const dialog = new FakeElement("div");
  dialog.setAttribute("role", "dialog");
  dialog.setAttribute("aria-modal", "true");
  const dialogInput = new FakeElement("div", {
    rect: {
      bottom: 700,
      height: 180,
      left: 120,
      right: 920,
      top: 520,
      width: 800,
    },
  });
  dialogInput.setAttribute("class", "ProseMirror");
  dialogInput.setAttribute("contenteditable", "true");
  dialogInput.setAttribute("role", "textbox");
  dialogInput.innerText = options.dialogInitialText ?? "Git 提交信息";
  const dialogToolbar = new FakeElement("div");
  const dialogControl = new FakeElement("button", {
    rect: {
      bottom: 690,
      height: 36,
      left: 960,
      right: 1160,
      top: 654,
      width: 200,
    },
  });
  dialogControl.textContent = "提交并推送";
  dialogControl.setAttribute("aria-haspopup", "menu");
  const slashCommandList = new FakeElement("div");
  slashCommandList.setAttribute("role", "listbox");
  const slashModelCommand = new FakeElement("button", {
    rect: {
      bottom: 140,
      height: 44,
      left: 120,
      right: 1160,
      top: 96,
      width: 1040,
    },
  });
  slashModelCommand.textContent = "模型";
  const slashGoalCommand = new FakeElement("button", {
    rect: {
      bottom: 96,
      height: 44,
      left: 120,
      right: 1160,
      top: 52,
      width: 1040,
    },
  });
  slashGoalCommand.textContent = "目标";
  const settingsPanel = new FakeElement("section");
  settingsPanel.setAttribute("data-testid", "settings-panel");
  const settingsInput = new FakeElement("div", {
    rect: {
      bottom: 300,
      height: 120,
      left: 100,
      right: 800,
      top: 180,
      width: 700,
    },
  });
  settingsInput.setAttribute("contenteditable", "true");
  settingsInput.setAttribute("role", "textbox");
  settingsInput.innerText = options.settingsInitialText ?? "自定义语气";
  const settingsToneControl = new FakeElement("button", {
    rect: {
      bottom: 290,
      height: 36,
      left: 980,
      right: 1120,
      top: 254,
      width: 140,
    },
  });
  settingsToneControl.textContent = "亲和";
  settingsToneControl.setAttribute("aria-haspopup", "menu");
  settingsPanel.appendChild(settingsInput);
  settingsPanel.appendChild(settingsToneControl);
  slashCommandList.appendChild(slashModelCommand);
  slashCommandList.appendChild(slashGoalCommand);
  let slashCommandsOpen = options.slashCommands === true;
  const includeComposer = options.composerDom !== false;
  const composerContainer = new FakeElement("div");
  composerContainer.appendChild(toolbar);
  documentElement.appendChild(body);
  body.appendChild(scope);
  if (includeComposer) {
    scope.appendChild(anchor);
    scope.appendChild(textarea);
    scope.appendChild(newChatInput);
    scope.appendChild(composerContainer);
    toolbar.appendChild(accessButton);
    toolbar.appendChild(modelButton);
    toolbar.appendChild(microphoneButton);
    toolbar.appendChild(sendButton);
    if (options.composerInnerControl) {
      newChatInput.appendChild(composerInnerControl);
    }
  }
  if (slashCommandsOpen) {
    scope.appendChild(slashCommandList);
  }
  if (options.settingsPanel) {
    scope.appendChild(settingsPanel);
  }
  if (options.dialogComposer || options.dialogControl) {
    scope.appendChild(dialog);
  }
  if (options.dialogComposer) {
    dialog.appendChild(dialogInput);
  }
  if (options.dialogControl) {
    dialog.appendChild(dialogToolbar);
    dialogToolbar.appendChild(dialogControl);
  }
  let fallbackInputs = options.newChatComposer
    ? [newChatInput]
    : includeComposer
      ? [textarea]
      : [];
  if (options.settingsPanel) {
    fallbackInputs = options.onlySettingsPanel
      ? [settingsInput]
      : [...fallbackInputs, settingsInput];
  }
  if (options.dialogComposer) {
    fallbackInputs = options.onlyDialogComposer
      ? [dialogInput]
      : [...fallbackInputs, dialogInput];
  }
  scope.querySelectorAll = (selector) => {
    if (
      selector ===
      ".ProseMirror[contenteditable='true'], [contenteditable='true'], [role='textbox']"
    ) {
      return includeComposer ? [textarea] : [];
    }
    if (selector === "button, [role='button']") {
      const controls = includeComposer
        ? [accessButton, modelButton, microphoneButton, sendButton]
        : [];
      if (options.composerInnerControl) controls.push(composerInnerControl);
      if (options.dialogControl) controls.push(dialogControl);
      if (options.settingsPanel) controls.push(settingsToneControl);
      if (slashCommandsOpen) {
        controls.push(slashModelCommand, slashGoalCommand);
      }
      return controls;
    }
    return [];
  };

  const findById = (root, id) => {
    if (!root || typeof root.children?.forEach !== "function") return null;
    if (root.id === id) return root;
    for (const child of root.children) {
      const found = findById(child, id);
      if (found) return found;
    }
    return null;
  };

  const document = {
    body,
    documentElement,
    createElement: (tagName) => new FakeElement(tagName),
    getElementById: (id) => findById(documentElement, id),
    querySelector: () => null,
    querySelectorAll: (selector) => {
      if (selector === "[data-above-composer-conversation-id]") {
        composerQueryCount += 1;
        return options.anchors === false ? [] : [anchor];
      }
      if (
        selector ===
        "main .ProseMirror[contenteditable='true'], main [contenteditable='true'], main [role='textbox'], .ProseMirror[contenteditable='true'], [contenteditable='true'][role='textbox']"
      ) {
        return options.fallbackTextareas === false ? [] : fallbackInputs;
      }
      return [];
    },
    addEventListener(type, handler) {
      const handlers = documentListeners.get(type) || [];
      handlers.push(handler);
      documentListeners.set(type, handlers);
    },
    removeEventListener(type, handler) {
      const handlers = documentListeners.get(type);
      if (!handlers) return;
      documentListeners.set(type, handlers.filter((candidate) => candidate !== handler));
    },
  };

  let geometryMeasureCount = 0;
  let nowMs = 0;
  let nextTimerId = 1;
  const scheduledTimers = new Map();
  const fakeSetTimeout = (callback, delay = 0, ...args) => {
    const id = nextTimerId;
    nextTimerId += 1;
    scheduledTimers.set(id, {
      at: nowMs + Math.max(0, Number(delay) || 0),
      callback: () => callback(...args),
    });
    return id;
  };
  const fakeClearTimeout = (id) => {
    scheduledTimers.delete(id);
  };
  const drainMicrotasks = async () => {
    for (let index = 0; index < 8; index += 1) {
      await Promise.resolve();
    }
  };
  const advance = async (ms = 40) => {
    await drainMicrotasks();
    const target = nowMs + Math.max(0, Number(ms) || 0);
    let steps = 0;
    while (steps < 200) {
      steps += 1;
      let nextEntry = null;
      for (const [id, entry] of scheduledTimers) {
        if (
          entry.at <= target
          && (
            !nextEntry
            || entry.at < nextEntry.entry.at
            || (entry.at === nextEntry.entry.at && id < nextEntry.id)
          )
        ) {
          nextEntry = { id, entry };
        }
      }
      if (!nextEntry) break;
      scheduledTimers.delete(nextEntry.id);
      nowMs = nextEntry.entry.at;
      nextEntry.entry.callback();
      await drainMicrotasks();
    }
    nowMs = target;
    await drainMicrotasks();
  };
  activeClock = { advance };

  const window = {
    innerHeight: 800,
    innerWidth: 1280,
    location: { href: options.locationHref ?? "codex://conversation/1" },
    __codeyInjectionStatus: {
      "prompt-optimize": { status: "executed", detail: null, error: null },
    },
    addEventListener(type, handler) {
      const handlers = windowListeners.get(type) || [];
      handlers.push(handler);
      windowListeners.set(type, handlers);
    },
    removeEventListener(type, handler) {
      const handlers = windowListeners.get(type);
      if (!handlers) return;
      windowListeners.set(type, handlers.filter((candidate) => candidate !== handler));
    },
    setTimeout: fakeSetTimeout,
    clearTimeout: fakeClearTimeout,
    CustomEvent: class {
      constructor(type, init = {}) {
        this.type = type;
        this.detail = init.detail;
      }
    },
    dispatchEvent(event) {
      statusEvents.push(event);
      return true;
    },
    getComputedStyle: (element) => {
      geometryMeasureCount += 1;
      return {
        display: "block",
        visibility: "visible",
        flexDirection: "row",
        ...element.style,
      };
    },
  };

  const sandbox = {
    document,
    window,
    MutationObserver: FakeMutationObserver,
    Event: FakeEvent,
    InputEvent: FakeEvent,
    setTimeout: fakeSetTimeout,
    clearTimeout: fakeClearTimeout,
    HTMLElement: class HTMLElement {},
    HTMLTextAreaElement: class HTMLTextAreaElement {},
  };
  const bridge = async (path, payload) => {
    calls.push({ path, payload });
    if (path === "/settings/get") return config;
    if (path === "/api/optimize_prompt") return optimizeResult;
    return {};
  };
  if (options.bridgeReady !== false) {
    sandbox.window.__codexSessionDeleteBridge = bridge;
  }
  const context = vm.createContext(sandbox);
  vm.runInContext(source, context);
  const installedObserver = latestMutationObserver;

  return {
    anchor,
    calls,
    dialog,
    dialogControl,
    dialogInput,
    inputEvents,
    injectionStatus: window.__codeyInjectionStatus["prompt-optimize"],
    statusEvents,
    newChatInput,
    composerContainer,
    composerInnerControl,
    settingsPanel,
    settingsInput,
    settingsToneControl,
    textarea,
    toolbar,
    accessButton,
    modelButton,
    slashCommandList,
    scope,
    getElementById: (id) => findById(documentElement, id),
    getComposerQueryCount: () => composerQueryCount,
    getGeometryMeasureCount: () => geometryMeasureCount,
    measureGeometryWhile: (run) => {
      const previousCounter = activeGeometryCounter;
      const counter = { count: 0 };
      activeGeometryCounter = counter;
      try {
        run();
      } finally {
        activeGeometryCounter = previousCounter;
      }
      return counter.count;
    },
    advance,
    getListenerCount: (target, type) => (
      target === "document"
        ? (documentListeners.get(type) || []).length
        : (windowListeners.get(type) || []).length
    ),
    measureGeometryAfter: async (run, waitMs = 140) => {
      const previousCounter = activeGeometryCounter;
      const counter = { count: 0 };
      activeGeometryCounter = counter;
      try {
        run();
        await advance(waitMs);
      } finally {
        activeGeometryCounter = previousCounter;
      }
      return counter.count;
    },
    emitWindowEvent: (type) => {
      for (const handler of windowListeners.get(type) || []) {
        handler.call(window);
      }
    },
    getObserverState: () => ({
      active: installedObserver?.observed === true,
      disconnectCalls: installedObserver?.disconnectCalls ?? 0,
      observeCalls: installedObserver?.observeCalls ?? 0,
      observesCharacterData: installedObserver?.options?.characterData === true,
    }),
    snapshot: () => context.window.__codeyPromptOptimize.snapshot(),
    setConfig: (next) => {
      config = next;
    },
    setBridgeReady: () => {
      context.window.__codexSessionDeleteBridge = bridge;
    },
    emitConfigChanged: () => {
      for (const handler of windowListeners.get("codey:config-changed") || []) {
        handler.call(window);
      }
    },
    emitMutation: (mutations = [{ type: "childList", target: documentElement }]) => {
      if (installedObserver?.observed) installedObserver.callback(mutations);
    },
    emitInput: (target = textarea) => {
      for (const handler of documentListeners.get("input") || []) {
        handler.call(document, { type: "input", target });
      }
    },
    setFallbackInputs: (inputs) => {
      fallbackInputs = inputs;
    },
    setTextareaVisible: (visible) => {
      textarea.visible = visible;
      newChatInput.visible = visible;
    },
    openSlashCommands: () => {
      if (slashCommandsOpen) return;
      slashCommandsOpen = true;
      scope.appendChild(slashCommandList);
    },
    setLocationHref: (href) => {
      window.location.href = href;
    },
  };
};

test("retries config loading when the bridge becomes ready after injection", async () => {
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    bridgeReady: false,
  });
  env.setBridgeReady();
  await flush(180);

  assert.ok(env.getElementById("codey-prompt-optimize-button"));
  assert.equal(env.snapshot().ready, true);
});

test("mounts the optimize button when enabled and an API key is configured", async () => {
  const env = createEnvironment({ enabled: true, apiKeyConfigured: true });
  await flush();

  const button = env.getElementById("codey-prompt-optimize-button");
  assert.ok(button, "button should be mounted");
  assert.equal(button.dataset.codeyPromptOptimize, "true");
  assert.equal(button.dataset.codeyPromptOptimizeLayout, "access-picker");
  assert.equal(button.style.display, "inline-flex");
  assert.equal(button.disabled, true);
  assert.equal(button.getAttribute("aria-disabled"), "true");
  assert.equal(button.parentElement, env.toolbar);
  assert.equal(env.snapshot().buttonState, "visible");
  assert.deepEqual(env.toolbar.children.slice(0, 3), [
    env.accessButton,
    button,
    env.modelButton,
  ]);
  assert.equal(env.snapshot().enabled, true);
  assert.equal(env.snapshot().ready, true);
  assert.equal(env.snapshot().buttonDisabled, true);
  assert.deepEqual(env.getObserverState(), {
    active: true,
    disconnectCalls: 0,
    observeCalls: 1,
    observesCharacterData: true,
  });
});

test("conversation changes promote a pending scan without waiting for the normal debounce", async () => {
  const env = createEnvironment(); await flush();
  const button = env.getElementById("codey-prompt-optimize-button");
  // 普通输入框变化先安排延迟扫描，再切换会话并重建按钮所在行。
  env.emitMutation([{ type: "childList", target: env.textarea }]);
  button.remove();
  env.anchor.setAttribute("data-above-composer-conversation-id", "conversation-2");
  env.emitMutation([{ type: "attributes", target: env.anchor, attributeName: "data-above-composer-conversation-id" }]);
  await flush();
  assert.equal(button.parentElement, env.toolbar);
  assert.equal(button.style.display, "inline-flex");
});

test("restores a removed optimize button promptly and coalesces repeated composer mutations", async () => {
  const env = createEnvironment(); await flush();
  const button = env.getElementById("codey-prompt-optimize-button");
  button.remove();
  const before = env.getComposerQueryCount();
  for (let i = 0; i < 20; i++) {
    env.emitMutation([{ type: "childList", target: env.textarea }]);
  }
  assert.equal(env.getComposerQueryCount(), before);
  await flush();
  assert.equal(button.parentElement, env.toolbar);
  assert.ok(env.getComposerQueryCount() - before <= 2);
});

test("keeps raw turn changes from scanning while the mounted button has no insertion target", async () => {
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    anchors: false,
    newChatComposer: true,
  });
  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");
  env.modelButton.setAttribute("aria-label", "模型");
  env.accessButton.visible = false;
  env.emitMutation([
    {
      type: "attributes",
      target: env.accessButton,
      attributeName: "hidden",
    },
  ]);
  await flush(280);
  assert.equal(button.parentElement, env.toolbar);
  assert.equal(button.style.display, "none");
  assert.equal(env.snapshot().buttonState, "hidden");

  const beforeQueries = env.getComposerQueryCount();
  const beforeMeasurements = env.getGeometryMeasureCount();
  const turn = new FakeElement("article");
  for (let index = 0; index < 30; index += 1) {
    const delta = new FakeElement("span");
    turn.appendChild(delta);
    env.emitMutation([
      {
        type: "childList",
        target: turn,
        addedNodes: [delta],
        removedNodes: [],
      },
    ]);
  }
  await flush(20);
  assert.equal(env.getComposerQueryCount(), beforeQueries);
  assert.equal(env.getGeometryMeasureCount(), beforeMeasurements);

  env.newChatInput.innerText = "连续 turn 后仍需写入";
  env.emitInput(env.newChatInput);
  await flush();
  assert.equal(button.disabled, false);
});

test("relocates a hidden mounted button for composer replacements and geometry changes", async () => {
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    anchors: false,
    newChatComposer: true,
  });
  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");
  env.modelButton.setAttribute("aria-label", "模型");
  env.accessButton.visible = false;
  env.emitMutation([
    {
      type: "attributes",
      target: env.accessButton,
      attributeName: "hidden",
    },
  ]);
  await flush(280);
  assert.equal(button.style.display, "none");
  assert.equal(env.snapshot().buttonState, "hidden");

  const replacementActions = new FakeElement("div");
  replacementActions.style.display = "flex";
  const replacementAccess = new FakeElement("button", {
    rect: {
      bottom: 290,
      height: 36,
      left: 120,
      right: 240,
      top: 254,
      width: 120,
    },
  });
  replacementAccess.textContent = "完全访问";
  replacementActions.appendChild(replacementAccess);
  env.composerContainer.appendChild(replacementActions);
  env.accessButton.remove();
  env.scope.querySelectorAll = (selector) => {
    if (selector === "button, [role='button']") {
      return [replacementAccess, env.modelButton];
    }
    if (
      selector ===
      ".ProseMirror[contenteditable='true'], [contenteditable='true'], [role='textbox']"
    ) {
      return [];
    }
    return [];
  };
  env.emitMutation([
    {
      type: "childList",
      target: env.composerContainer,
      addedNodes: [replacementActions],
      removedNodes: [env.accessButton],
    },
  ]);
  await flush(280);
  assert.equal(button.parentElement, replacementActions);
  assert.equal(button.style.display, "inline-flex");

  replacementAccess.visible = false;
  env.emitMutation([
    {
      type: "attributes",
      target: replacementAccess,
      attributeName: "hidden",
    },
  ]);
  await flush(280);
  assert.equal(button.style.display, "none");

  const scrollMeasurements = await env.measureGeometryAfter(() => {
    env.emitWindowEvent("scroll");
  });
  assert.ok(scrollMeasurements > 0);

  const resizeMeasurements = await env.measureGeometryAfter(() => {
    env.emitWindowEvent("resize");
  });
  assert.ok(resizeMeasurements > 0);
});

test("keeps the optimize button in the left access row when it has a single native child", async () => {
  const env = createEnvironment();
  const accessActions = new FakeElement("div");
  accessActions.style.display = "flex";
  const pickerWrapper = new FakeElement("div");
  pickerWrapper.appendChild(env.accessButton);
  accessActions.appendChild(pickerWrapper);
  env.toolbar.insertBefore(accessActions, env.modelButton);
  await flush();

  const button = env.getElementById("codey-prompt-optimize-button");
  assert.equal(button.parentElement, accessActions);
  assert.deepEqual(accessActions.children, [pickerWrapper, button]);

  // 原生控件增减后，按钮仍应留在同一行。
  const status = new FakeElement("span");
  accessActions.appendChild(status);
  env.emitMutation([{ type: "childList", target: accessActions }]);
  await flush(280);
  status.remove();
  env.emitMutation([{ type: "childList", target: accessActions }]);
  await flush(280);

  assert.equal(button.parentElement, accessActions);
  assert.deepEqual(accessActions.children, [pickerWrapper, button]);
});

test("repositions after a picker wrapper changes into a horizontal action row", async () => {
  const env = createEnvironment();
  const pickerWrapper = new FakeElement("div");
  pickerWrapper.appendChild(env.accessButton);
  env.toolbar.insertBefore(pickerWrapper, env.modelButton);
  await flush();

  const button = env.getElementById("codey-prompt-optimize-button");
  assert.equal(button.parentElement, env.toolbar);
  pickerWrapper.style.display = "inline-flex";
  env.emitMutation([{ type: "attributes", target: pickerWrapper, attributeName: "style" }]);
  await flush(280);
  assert.deepEqual(pickerWrapper.children, [env.accessButton, button]);

  pickerWrapper.style.display = "block";
  env.emitMutation([{ type: "attributes", target: pickerWrapper, attributeName: "style" }]);
  await flush(280);
  assert.equal(button.parentElement, env.toolbar);
  assert.equal(pickerWrapper.nextElementSibling, button);
});

test("keeps the left position while model controls change and the access mode changes", async () => {
  const env = createEnvironment();
  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");
  env.modelButton.setAttribute("aria-label", "模型");

  for (const label of ["默认", "只读", "Full access", "Default", "Default permissions"]) {
    env.accessButton.textContent = label;
    const modelActions = new FakeElement("div");
    modelActions.style.display = "flex";
    modelActions.appendChild(env.modelButton);
    env.toolbar.appendChild(modelActions);
    env.emitMutation([{ type: "childList", target: env.toolbar }]);
    await flush(280);
    assert.equal(button.parentElement, env.toolbar);
    assert.equal(env.accessButton.nextElementSibling, button);
  }
});

test("hides the button while the access picker is absent instead of moving beside the model", async () => {
  const env = createEnvironment();
  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");
  env.accessButton.visible = false;
  env.emitMutation([{ type: "attributes", target: env.accessButton, attributeName: "hidden" }]);
  await flush(280);
  assert.equal(button.style.display, "none");

  env.accessButton.visible = true;
  env.emitMutation([{ type: "attributes", target: env.accessButton, attributeName: "hidden" }]);
  await flush(280);
  assert.equal(button.style.display, "inline-flex");
  assert.equal(env.accessButton.nextElementSibling, button);
});

test("restores the left button when the native toolbar removes injected children", async () => {
  const env = createEnvironment();
  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");
  button.remove();
  env.emitMutation([{ type: "childList", target: env.toolbar, removedNodes: [button] }]);
  await flush(280);

  assert.equal(env.getElementById("codey-prompt-optimize-button"), button);
  assert.equal(env.accessButton.nextElementSibling, button);
  assert.equal(button.style.display, "inline-flex");
});

test("mounts the optimize button for an enabled Codey route without a manual key", async () => {
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: false,
    mode: "codeyRoute",
  });
  await flush();

  assert.ok(env.getElementById("codey-prompt-optimize-button"));
  assert.equal(env.snapshot().enabled, true);
});

test("keeps the original dark treatment at a 26px height", async () => {
  const env = createEnvironment({ enabled: true, apiKeyConfigured: true });
  await flush();

  const button = env.getElementById("codey-prompt-optimize-button");
  const style = env.getElementById("codey-prompt-optimize-style");
  assert.match(style.textContent, /height: 26px !important/);
  assert.match(style.textContent, /background:\s*light-dark/);
  assert.doesNotMatch(style.textContent, /--codey-ai-/);
  assert.doesNotMatch(button.innerHTML, /codey-prompt-optimize-ai-gradient/);
});

test("enables the optimize button only while the composer has content", async () => {
  const env = createEnvironment({ enabled: true, apiKeyConfigured: true });
  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");

  env.textarea.innerText = "   ";
  env.emitInput();
  await flush();
  assert.equal(button.disabled, true);

  env.textarea.innerText = "需要优化的提示词";
  env.emitInput();
  await flush();
  assert.equal(button.disabled, false);
  assert.equal(button.getAttribute("aria-disabled"), "false");

  env.textarea.innerText = "";
  env.emitInput();
  await flush();
  assert.equal(button.disabled, true);
});

test("does not mount the button when the feature is disabled", async () => {
  const env = createEnvironment({ enabled: false, apiKeyConfigured: true });
  await flush();

  assert.equal(env.getElementById("codey-prompt-optimize-button"), null);
  assert.equal(env.snapshot().enabled, false);
  assert.deepEqual(env.getObserverState(), {
    active: false,
    disconnectCalls: 0,
    observeCalls: 0,
    observesCharacterData: false,
  });
});

test("disconnects the document observer when prompt optimization is turned off", async () => {
  const env = createEnvironment({ enabled: true, apiKeyConfigured: true });
  await flush();
  assert.equal(env.getObserverState().active, true);

  env.setConfig({
    promptOptimization: { enabled: false, apiKeyConfigured: true },
  });
  env.emitConfigChanged();
  await flush();

  const scansAfterDisable = env.getComposerQueryCount();
  assert.deepEqual(env.getObserverState(), {
    active: false,
    disconnectCalls: 1,
    observeCalls: 1,
    observesCharacterData: true,
  });
  assert.equal(
    env.getElementById("codey-prompt-optimize-button").style.display,
    "none",
  );
  env.emitMutation();
  await flush(300);
  assert.equal(env.getComposerQueryCount(), scansAfterDisable);
});

test("does not mount the button when no API key is configured yet", async () => {
  const env = createEnvironment({ enabled: true, apiKeyConfigured: false });
  await flush();

  assert.equal(env.getElementById("codey-prompt-optimize-button"), null);
});

test("keeps the button hidden when no composer input is found", async () => {
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    anchors: false,
    fallbackTextareas: false,
  });
  await flush();

  assert.equal(env.getElementById("codey-prompt-optimize-button"), null);
});

test("does not mount the button for settings textboxes", async () => {
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    anchors: false,
    composerDom: false,
    settingsPanel: true,
    onlySettingsPanel: true,
  });
  await flush();

  assert.equal(env.getElementById("codey-prompt-optimize-button"), null);
  assert.equal(env.snapshot().hasInput, false);
});

test("does not use settings controls as insertion targets", async () => {
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    settingsPanel: true,
  });
  await flush();

  const button = env.getElementById("codey-prompt-optimize-button");
  assert.ok(button, "the normal composer should still receive the button");
  assert.equal(button.parentElement, env.toolbar);
  assert.equal(env.settingsToneControl.parentElement, env.settingsPanel);
  assert.equal(env.settingsToneControl.parentElement.contains(button), false);
});

test("ignores Git commit textboxes inside modal dialogs", async () => {
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    anchors: false,
    dialogComposer: true,
    initialText: "正常对话提示词",
  });
  await flush();

  const button = env.getElementById("codey-prompt-optimize-button");
  assert.ok(button, "the normal composer should still receive the button");
  button.dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });
  await flush();

  const optimizeCall = env.calls.find(
    (call) => call.path === "/api/optimize_prompt",
  );
  assert.equal(optimizeCall?.payload.text, "正常对话提示词");
  assert.equal(env.textarea.innerText, "优化后的提示词");
  assert.equal(env.dialogInput.innerText, "Git 提交信息");
});

test("does not use controls inside modal dialogs as insertion targets", async () => {
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    dialogControl: true,
  });
  await flush();

  const button = env.getElementById("codey-prompt-optimize-button");
  assert.ok(button);
  assert.equal(button.parentElement, env.toolbar);
  assert.equal(env.dialogControl.parentElement.parentElement, env.dialog);
});

test("keeps the optimize button in the composer when slash commands open", async () => {
  const env = createEnvironment({ enabled: true, apiKeyConfigured: true });
  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");
  assert.equal(button.parentElement, env.toolbar);

  env.openSlashCommands();
  env.emitMutation([
    {
      type: "childList",
      target: env.scope,
      addedNodes: [env.slashCommandList],
      removedNodes: [],
    },
  ]);
  await flush(280);

  assert.equal(button.parentElement, env.toolbar);
  assert.equal(env.slashCommandList.contains(button), false);
});

test("mounts the optimize button for a new-chat contenteditable composer", async () => {
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    anchors: false,
    newChatComposer: true,
  });
  await flush();

  const button = env.getElementById("codey-prompt-optimize-button");
  assert.ok(button, "new-chat composer should receive the optimize button");
  assert.equal(button.style.display, "inline-flex");
  assert.equal(button.getAttribute("contenteditable"), "false");
  assert.equal(env.snapshot().hasInput, true);
});

test("does not insert the optimize button into contenteditable link controls", async () => {
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    anchors: false,
    newChatComposer: true,
    newChatInitialText: "第一段\n第二段\nhttps://example.com/model-2026",
    composerInnerControl: true,
  });
  await flush();

  const button = env.getElementById("codey-prompt-optimize-button");
  assert.ok(button, "contenteditable composer should still receive the button");
  assert.equal(button.parentElement, env.toolbar);
  assert.equal(env.newChatInput.contains(button), false);
  assert.equal(env.composerInnerControl.parentElement, env.newChatInput);
});

test("removes the optimize button if rich paste moves its toolbar into the contenteditable composer", async () => {
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    anchors: false,
    newChatComposer: true,
    newChatInitialText: "第一段\n第二段\nhttps://example.com/model-2026",
  });
  await flush();

  const button = env.getElementById("codey-prompt-optimize-button");
  assert.ok(button, "button starts in the safe composer toolbar");
  assert.equal(button.parentElement, env.toolbar);
  assert.equal(env.newChatInput.contains(button), false);

  env.newChatInput.appendChild(env.toolbar);
  env.emitMutation([
    {
      type: "childList",
      target: env.newChatInput,
      addedNodes: [env.toolbar],
      removedNodes: [],
    },
  ]);
  await flush(280);

  assert.equal(env.getElementById("codey-prompt-optimize-button"), null);
  assert.equal(env.newChatInput.contains(button), false);
  assert.equal(env.snapshot().hasButton, false);
});

test("rescans when a connected composer is replaced during navigation", async () => {
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    anchors: false,
  });
  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");
  assert.ok(button);

  env.textarea.visible = false;
  const nextInput = new FakeElement("div");
  nextInput.setAttribute("contenteditable", "true");
  nextInput.setAttribute("role", "textbox");
  nextInput.innerText = "新对话里的提示词";
  env.scope.appendChild(nextInput);
  env.setFallbackInputs([env.textarea, nextInput]);
  env.emitMutation([
    {
      type: "childList",
      target: env.scope,
      addedNodes: [nextInput],
      removedNodes: [],
    },
  ]);
  await flush(280);

  button.dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });
  await flush();

  assert.equal(nextInput.innerText, "优化后的提示词");
  assert.equal(env.textarea.innerText, "");
});

test("skips geometry scans for child and character changes inside the tracked input", async () => {
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    anchors: false,
    newChatComposer: true,
  });
  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");
  const before = env.getComposerQueryCount();
  const text = new FakeElement("span");
  env.newChatInput.appendChild(text);

  env.emitMutation([
    {
      type: "childList",
      target: env.newChatInput,
      addedNodes: [text],
      removedNodes: [],
    },
    {
      type: "childList",
      target: env.newChatInput,
      addedNodes: [],
      removedNodes: [text],
    },
    { type: "characterData", target: text },
    {
      type: "attributes",
      target: env.newChatInput,
      attributeName: "contenteditable",
    },
    {
      type: "attributes",
      target: env.newChatInput,
      attributeName: "placeholder",
    },
  ]);
  await flush(280);

  assert.equal(env.getComposerQueryCount(), before);
  assert.equal(button.parentElement, env.toolbar);

  env.newChatInput.innerText = "即时状态";
  env.emitInput(text);
  await flush();
  assert.equal(button.disabled, false);
  assert.equal(env.getComposerQueryCount(), before);
});

test("rescans for structural changes outside the tracked input", async () => {
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    anchors: false,
    newChatComposer: true,
  });
  await flush();
  const before = env.getComposerQueryCount();
  const externalContainer = new FakeElement("div");
  externalContainer.appendChild(env.newChatInput);

  env.emitMutation([
    {
      type: "childList",
      target: env.composerContainer,
      addedNodes: [externalContainer],
      removedNodes: [],
    },
  ]);
  await flush(280);

  assert.ok(env.getComposerQueryCount() > before);
});

test("ignores unrelated DOM mutations while the composer remains connected", async () => {
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    anchors: false,
  });
  await flush();
  const queryCount = env.getComposerQueryCount();
  const unrelated = new FakeElement("aside");

  env.emitMutation([
    {
      type: "attributes",
      target: unrelated,
      attributeName: "class",
    },
  ]);
  await flush(280);

  assert.equal(env.getComposerQueryCount(), queryCount);
});

test("【自动化测试】合并观察器状态更新并只修复实际变化的按钮属性", async () => {
  const env = createEnvironment({ anchors: false, newChatComposer: true });
  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");
  let reads = 0;
  Object.defineProperty(env.newChatInput, "innerText", {
    get() {
      reads += 1;
      return "draft";
    },
  });
  const mutation = {
    type: "characterData",
    target: env.newChatInput,
    addedNodes: [],
    removedNodes: [],
  };
  const writes = { attributes: 0, disabled: 0 };
  const setAttribute = button.setAttribute.bind(button);
  button.setAttribute = (...args) => {
    if (args[0] === "aria-busy") writes.attributes += 1;
    return setAttribute(...args);
  };
  let disabledValue = button.disabled;
  Object.defineProperty(button, "disabled", {
    configurable: true,
    get() {
      return disabledValue;
    },
    set(value) {
      writes.disabled += 1;
      disabledValue = value;
    },
  });

  for (let index = 0; index < 100; index += 1) {
    env.emitInput(env.newChatInput);
    env.emitMutation([mutation]);
  }
  assert.equal(reads, 0, "输入事件和观察器回调不得同步读取 innerText");
  await flush();
  assert.equal(reads, 1);
  assert.deepEqual(
    writes,
    { attributes: 0, disabled: 1 },
    "按钮状态变化时允许一次 disabled 写入，随后不得重复写入",
  );
  assert.equal(button.disabled, false, "非空内容应立即启用优化按钮");

  writes.disabled = 0;
  button.setAttribute("aria-busy", "stale");
  writes.attributes = 0;
  env.emitInput(env.newChatInput);
  await flush();
  assert.equal(button.getAttribute("aria-busy"), "false");
  assert.deepEqual(writes, { attributes: 1, disabled: 0 });

  writes.attributes = 0;
  env.emitInput(env.newChatInput);
  await flush();
  assert.deepEqual(
    writes,
    { attributes: 0, disabled: 0 },
    "属性恢复后重复同步输入不得再次写入",
  );
});

test("【自动化测试】禁用提示词优化时取消排队的状态读取", async () => {
  const env = createEnvironment({ anchors: false, newChatComposer: true });
  await flush();
  let reads = 0;
  Object.defineProperty(env.newChatInput, "innerText", {
    get() {
      reads += 1;
      return "draft";
    },
  });
  env.emitInput(env.newChatInput);
  env.emitMutation([{
    type: "characterData",
    target: env.newChatInput,
    addedNodes: [],
    removedNodes: [],
  }]);
  env.setConfig({
    promptOptimization: { enabled: false, apiKeyConfigured: true },
  });
  env.emitConfigChanged();
  await flush();
  assert.equal(reads, 0);
});

test("【自动化测试】输入框切换后丢弃旧输入框排队的状态读取", async () => {
  const env = createEnvironment({
    anchors: false,
    newChatComposer: true,
    newChatInitialText: "旧输入框",
  });
  await flush();
  const oldInput = env.newChatInput;
  let oldReads = 0;
  let nextReads = 0;
  Object.defineProperty(oldInput, "innerText", {
    configurable: true,
    get() {
      oldReads += 1;
      return "";
    },
  });
  const mutation = {
    type: "characterData",
    target: oldInput,
    addedNodes: [],
    removedNodes: [],
  };

  // 先证明当前输入框的变化确实安排了异步读取。
  env.emitMutation([mutation]);
  assert.equal(oldReads, 0);
  await flush();
  assert.equal(oldReads, 1);
  assert.equal(env.getElementById("codey-prompt-optimize-button").disabled, true);

  oldReads = 0;
  env.emitMutation([mutation]);
  assert.equal(oldReads, 0);
  oldInput.visible = false;
  const nextInput = new FakeElement("div");
  nextInput.setAttribute("contenteditable", "true");
  nextInput.setAttribute("role", "textbox");
  env.scope.appendChild(nextInput);
  env.setFallbackInputs([nextInput]);
  Object.defineProperty(nextInput, "innerText", {
    configurable: true,
    get() {
      nextReads += 1;
      return "新输入框";
    },
  });
  // 设置更新会在 Promise 微任务中重新识别输入框，先于旧的定时任务。
  env.emitConfigChanged();
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();
  assert.ok(nextReads > 0, "新输入框应在旧定时任务执行前成为当前输入框");
  await flush();

  assert.equal(oldReads, 0, "旧输入框的排队任务失效后不得读取或回写状态");
  assert.equal(env.getElementById("codey-prompt-optimize-button").disabled, false);
});

test("clicking the button calls the bridge and replaces the composer text", async () => {
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    initialText: "写一个关于 Rust 的博客",
  });
  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");
  assert.equal(button.disabled, false);

  button.dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });
  await flush();

  const optimizeCall = env.calls.find(
    (call) => call.path === "/api/optimize_prompt",
  );
  assert.ok(
    optimizeCall,
    "optimize_prompt should be called through the bridge",
  );
  assert.equal(optimizeCall.payload.text, "写一个关于 Rust 的博客");
  assert.equal(env.textarea.innerText, "优化后的提示词");
  assert.equal(button.dataset.busy, "false");
});

test("shows a disabled loading state while optimization is pending", async () => {
  let resolveOptimization;
  const optimizeResult = new Promise((resolve) => {
    resolveOptimization = resolve;
  });
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    initialText: "原始提示词",
    optimizeResult,
  });
  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");

  button.dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });

  assert.equal(button.disabled, true);
  assert.equal(button.dataset.busy, "true");
  assert.equal(button.getAttribute("aria-busy"), "true");
  assert.equal(env.snapshot().buttonBusy, true);

  resolveOptimization({ optimized: "优化完成" });
  await flush();

  assert.equal(button.disabled, false);
  assert.equal(button.dataset.busy, "false");
  assert.equal(button.getAttribute("aria-busy"), "false");
  assert.equal(env.textarea.innerText, "优化完成");
});

test("restores a pending optimization to its original composer after navigation", async () => {
  let resolveOptimization;
  const optimizeResult = new Promise((resolve) => {
    resolveOptimization = resolve;
  });
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    anchors: false,
    initialText: "旧会话提示词",
    optimizeResult,
  });
  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");

  button.dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });

  env.setLocationHref("codex://conversation/2");
  env.textarea.visible = false;
  const nextInput = new FakeElement("div");
  nextInput.setAttribute("contenteditable", "true");
  nextInput.setAttribute("role", "textbox");
  nextInput.innerText = "新会话提示词";
  env.scope.appendChild(nextInput);
  env.setFallbackInputs([env.textarea, nextInput]);
  env.emitMutation([
    {
      type: "childList",
      target: env.scope,
      addedNodes: [nextInput],
      removedNodes: [],
    },
  ]);
  await flush(280);

  resolveOptimization({ optimized: "旧会话优化结果" });
  await flush();

  assert.equal(nextInput.innerText, "新会话提示词");
  assert.equal(env.textarea.innerText, "旧会话提示词");
  assert.equal(button.dataset.busy, "false");

  env.setLocationHref("codex://conversation/1");
  nextInput.visible = false;
  env.textarea.visible = true;
  env.setFallbackInputs([nextInput, env.textarea]);
  env.emitMutation([
    {
      type: "childList",
      target: env.scope,
      addedNodes: [],
      removedNodes: [],
    },
  ]);
  await flush(280);

  assert.equal(env.textarea.innerText, "旧会话优化结果");
  assert.equal(nextInput.innerText, "新会话提示词");
});

test("restores a pending optimization when the original conversation reuses a composer", async () => {
  let resolveOptimization;
  const optimizeResult = new Promise((resolve) => {
    resolveOptimization = resolve;
  });
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    initialText: "相同提示词",
    optimizeResult,
  });
  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");

  button.dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });
  env.anchor.setAttribute(
    "data-above-composer-conversation-id",
    "conversation-2",
  );

  resolveOptimization({ optimized: "旧会话优化结果" });
  await flush();

  assert.equal(env.textarea.innerText, "相同提示词");
  assert.equal(button.dataset.busy, "false");

  env.anchor.setAttribute(
    "data-above-composer-conversation-id",
    "conversation-1",
  );
  env.emitMutation([
    {
      type: "attributes",
      target: env.anchor,
      attributeName: "data-above-composer-conversation-id",
    },
  ]);
  await flush(280);

  assert.equal(env.textarea.innerText, "旧会话优化结果");
});

test("failed optimization keeps the original text and uses the global toast", async () => {
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    initialText: "原文",
    optimizeResult: { status: "failed", message: "API Key 无效" },
  });
  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");

  button.dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });
  await flush();

  assert.equal(env.textarea.innerText, "原文");
  const toast = env.getElementById("codey-runtime-toast");
  assert.ok(toast, "global error toast should be created");
  assert.equal(toast.dataset.tone, "error");
  assert.equal(toast.getAttribute("role"), "alert");
  assert.equal(toast.textContent, "API Key 无效");
});

test("清空输入框后在延后的状态更新前点击，仍不发送空的优化请求", async () => {
  const env = createEnvironment({ enabled: true, apiKeyConfigured: true, initialText: "draft" });
  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");
  assert.equal(button.disabled, false);
  env.textarea.innerText = "";
  env.emitInput();

  button.dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });
  await flush();

  assert.equal(
    env.calls.some((call) => call.path === "/api/optimize_prompt"),
    false,
  );
  assert.equal(button.disabled, true);
  assert.equal(env.getElementById("codey-runtime-toast"), null);
});

test("an empty composer keeps the button disabled without showing an error", async () => {
  const env = createEnvironment({ enabled: true, apiKeyConfigured: true });
  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");

  button.dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });
  await flush();

  assert.equal(
    env.calls.some((call) => call.path === "/api/optimize_prompt"),
    false,
  );
  assert.equal(button.disabled, true);
  assert.equal(env.getElementById("codey-runtime-toast"), null);
});

test("re-applies the switch when the console saves config", async () => {
  const env = createEnvironment({ enabled: false, apiKeyConfigured: true });
  await flush();
  assert.equal(env.getElementById("codey-prompt-optimize-button"), null);
  assert.equal(env.injectionStatus.status, "inactive");

  env.setConfig({
    promptOptimization: { enabled: true, apiKeyConfigured: true },
  });
  env.emitConfigChanged();
  await flush();

  assert.ok(env.getElementById("codey-prompt-optimize-button"));
  assert.equal(env.snapshot().enabled, true);
  assert.equal(env.injectionStatus.status, "effective");
  assert.deepEqual(
    { ...env.statusEvents.at(-1).detail },
    { id: "prompt-optimize", status: "effective" },
  );
  assert.equal(env.getObserverState().active, true);
  assert.equal(env.getObserverState().observeCalls, 1);
});

test("ignores outer container attribute mutations and scroll events while the inline button is mounted", async () => {
  const env = createEnvironment({ enabled: true, apiKeyConfigured: true });
  await flush();

  const button = env.getElementById("codey-prompt-optimize-button");
  assert.ok(button);
  assert.equal(button.style.display, "inline-flex");

  // Simulate real DOM where outer containers (<main>/body/scope) return the
  // descendant composer anchor when queried downward with querySelector.
  env.scope.querySelector = (selector) => (
    selector === "[data-above-composer-conversation-id]" ? env.anchor : null
  );

  const beforeQueries = env.getComposerQueryCount();
  const beforeMeasures = env.getGeometryMeasureCount();

  env.emitMutation([
    {
      type: "attributes",
      target: env.scope,
      attributeName: "class",
    },
    {
      type: "attributes",
      target: env.scope,
      attributeName: "style",
    },
  ]);
  const scrollMeasurements = await env.measureGeometryAfter(() => {
    env.emitWindowEvent("scroll");
  }, 260);

  assert.equal(scrollMeasurements, 0);
  assert.equal(env.getComposerQueryCount(), beforeQueries);
  assert.equal(env.getGeometryMeasureCount(), beforeMeasures);
});

test("binds active listeners only while enabled and fast-skips turn-internal mutations", async () => {
  const env = createEnvironment({ enabled: false, apiKeyConfigured: true });
  await flush();
  for (const type of ["scroll", "resize", "hashchange", "popstate"]) {
    assert.equal(env.getListenerCount("window", type), 0, `${type} stays unbound while disabled`);
  }
  assert.equal(env.getListenerCount("document", "input"), 0, "input stays unbound while disabled");

  env.setConfig({ promptOptimization: { enabled: true, apiKeyConfigured: true } });
  env.emitConfigChanged();
  await flush();
  for (const type of ["scroll", "resize", "hashchange", "popstate"]) {
    assert.equal(env.getListenerCount("window", type), 1, `${type} binds when enabled`);
  }
  assert.equal(env.getListenerCount("document", "input"), 1);

  const turn = new FakeElement("div");
  turn.setAttribute("data-turn-key", "turn-fast-skip");
  const chunk = new FakeElement("span");
  turn.appendChild(chunk);
  const queriesBefore = env.getComposerQueryCount();
  const measuresBefore = env.getGeometryMeasureCount();
  env.emitMutation([{ type: "childList", target: turn, addedNodes: [chunk], removedNodes: [] }]);
  await flush(280);
  assert.equal(env.getComposerQueryCount(), queriesBefore);
  assert.equal(env.getGeometryMeasureCount(), measuresBefore);

  env.setConfig({ promptOptimization: { enabled: false, apiKeyConfigured: true } });
  env.emitConfigChanged();
  await flush();
  for (const type of ["scroll", "resize", "hashchange", "popstate"]) {
    assert.equal(env.getListenerCount("window", type), 0, `${type} unbinds when disabled`);
  }
  assert.equal(env.getListenerCount("document", "input"), 0);
});

test("writes optimized text through ProseMirror pmViewDesc.view.dispatch without clobbering innerText", async () => {
  const dispatchedTransactions = [];
  const insertTextCalls = [];
  let docText = "第一段\n第二段";
  let focused = 0;
  let innerTextSetterCalls = 0;
  const pmView = {
    focus() {
      focused += 1;
    },
    get state() {
      return {
        doc: {
          content: { size: docText.length + 4 },
          textBetween(from, to, blockSep) {
            assert.equal(from, 0);
            assert.equal(to, docText.length + 4);
            assert.equal(blockSep, "\n");
            return docText;
          },
        },
        tr: {
          insertText(text, from, to) {
            insertTextCalls.push({ text, from, to });
            return { kind: "pm-insert-text", text, from, to };
          },
          scrollIntoView() {
            return { kind: "pm-insert-text-scrolled", text: insertTextCalls.at(-1).text };
          },
        },
      };
    },
    dispatch(tr) {
      dispatchedTransactions.push(tr);
      docText = insertTextCalls.at(-1).text;
    },
  };
  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    initialText: "stale dom text",
    pmViewDesc: { parent: { view: pmView } },
    optimizeResult: { optimized: "ProseMirror 事务写入结果" },
  });
  Object.defineProperty(env.textarea, "innerText", {
    configurable: true,
    get() {
      return "stale dom text";
    },
    set() {
      innerTextSetterCalls += 1;
    },
  });
  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");
  assert.equal(button.disabled, false);

  button.dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });
  await flush();

  const optimizeCall = env.calls.find((call) => call.path === "/api/optimize_prompt");
  assert.equal(optimizeCall?.payload.text, "第一段\n第二段");
  assert.deepEqual(insertTextCalls, [{
    text: "ProseMirror 事务写入结果",
    from: 0,
    to: "第一段\n第二段".length + 4,
  }]);
  assert.equal(dispatchedTransactions.length, 1);
  assert.equal(innerTextSetterCalls, 0);
  assert.equal(focused, 1);
});

test("resolves ProseMirror view on a child .ProseMirror inside a textbox wrapper", async () => {
  const dispatched = [];
  let docText = "子级 ProseMirror 文本";
  const childPm = new FakeElement("div");
  childPm.setAttribute("class", "ProseMirror");
  childPm.pmViewDesc = {
    view: {
      focus() {},
      get state() {
        return {
          doc: {
            content: { size: 12 },
            textContent: docText,
          },
          tr: {
            insertText(text, from, to) {
              return { text, from, to };
            },
          },
        };
      },
      dispatch(tr) {
        dispatched.push(tr);
        docText = tr.text;
      },
    },
  };
  const wrapperInput = new FakeElement("div");
  wrapperInput.setAttribute("role", "textbox");
  wrapperInput.appendChild(childPm);
  wrapperInput.querySelector = (selector) => (
    selector === ".ProseMirror" ? childPm : null
  );

  const env = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    anchors: false,
    optimizeResult: { optimized: "子级回写成功" },
  });
  env.textarea.visible = false;
  env.scope.appendChild(wrapperInput);
  env.setFallbackInputs([wrapperInput]);
  env.emitMutation([{ type: "childList", target: env.scope, addedNodes: [wrapperInput], removedNodes: [] }]);
  await flush(280);

  const button = env.getElementById("codey-prompt-optimize-button");
  button.dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });
  await flush();

  assert.deepEqual(dispatched, [{ text: "子级回写成功", from: 0, to: 12 }]);
});

test("refreshButton reads composer text at most once without pending optimizations and skips edited drafts", async () => {
  let resolveOptimization;
  const optimizeResult = new Promise((resolve) => {
    resolveOptimization = resolve;
  });
  const env = createEnvironment({
    enabled: false,
    apiKeyConfigured: true,
    initialText: "原始草稿",
    optimizeResult,
  });
  await flush();

  let currentText = "原始草稿";
  let reads = 0;
  let writes = 0;
  Object.defineProperty(env.textarea, "innerText", {
    configurable: true,
    get() {
      reads += 1;
      return currentText;
    },
    set(value) {
      writes += 1;
      currentText = value;
    },
  });

  env.setConfig({
    promptOptimization: { enabled: true, apiKeyConfigured: true },
  });
  env.emitConfigChanged();
  await flush();
  assert.equal(
    reads,
    1,
    "首次绑定输入框时无待恢复结果，refreshButton 仅在 updateButtonState 读取一次文本",
  );

  // 同一输入框的重新扫描在无 pending 结果时不得触发额外的草稿读取。
  reads = 0;
  const extraControl = new FakeElement("button");
  env.toolbar.appendChild(extraControl);
  env.emitMutation([
    {
      type: "childList",
      target: env.toolbar,
      addedNodes: [extraControl],
      removedNodes: [],
    },
  ]);
  await flush(280);
  assert.equal(reads, 0, "无 pending 优化时重扫同一输入框不得重复读取文本");

  const button = env.getElementById("codey-prompt-optimize-button");
  button.dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });

  env.anchor.setAttribute(
    "data-above-composer-conversation-id",
    "conversation-2",
  );
  resolveOptimization({ optimized: "优化后的草稿" });
  await flush();
  assert.equal(writes, 0, "切到其他会话时不得覆盖当前输入框");

  // 返回原会话前草稿已被修改：命中 pending 时只读取一次校验文本，且不得覆盖新草稿。
  currentText = "用户已编辑的新草稿";
  reads = 0;
  env.anchor.setAttribute(
    "data-above-composer-conversation-id",
    "conversation-1",
  );
  env.emitMutation([
    {
      type: "attributes",
      target: env.anchor,
      attributeName: "data-above-composer-conversation-id",
    },
  ]);
  await flush(280);
  assert.equal(reads, 1, "命中 pending 优化时只读取一次草稿做一致性校验");
  assert.equal(writes, 0);
  assert.equal(currentText, "用户已编辑的新草稿");
});

test("mounts via data-composer-navigation-target='permissions' without aria-label or title across arbitrary locales", async () => {
  for (const label of ["请求批准", "帮我批准", "自定义", "要求核准", "権限を変更"]) {
    const env = createEnvironment({
      enabled: true,
      apiKeyConfigured: true,
      anchors: false,
      newChatComposer: true,
    });
    env.accessButton.setAttribute("data-composer-navigation-target", "permissions");
    env.accessButton.removeAttribute("aria-label");
    env.accessButton.removeAttribute("title");
    env.accessButton.textContent = label;
    env.modelButton.removeAttribute("aria-label");
    env.modelButton.removeAttribute("title");
    env.modelButton.textContent = "Sol 极高";
    await flush();

    const button = env.getElementById("codey-prompt-optimize-button");
    assert.ok(button, `button should mount for permissions target label "${label}"`);
    assert.equal(button.style.display, "inline-flex");
    assert.equal(button.parentElement, env.toolbar);
    assert.equal(env.accessButton.nextElementSibling, button);
    assert.equal(env.snapshot().hasInput, true);
  }
});

test("prefers data-composer-navigation-target='permissions' over text-matched controls and never hijacks other navigation targets", async () => {
  const env = createEnvironment({ enabled: true, apiKeyConfigured: true });
  env.accessButton.setAttribute("data-composer-navigation-target", "permissions");
  env.accessButton.removeAttribute("aria-label");
  env.accessButton.removeAttribute("title");
  env.accessButton.textContent = "権限を変更";

  const competingButton = new FakeElement("button", {
    rect: {
      bottom: 290,
      height: 36,
      left: 260,
      right: 380,
      top: 254,
      width: 120,
    },
  });
  competingButton.textContent = "Full access";
  competingButton.setAttribute("aria-haspopup", "menu");
  env.toolbar.insertBefore(competingButton, env.modelButton);

  const envPicker = new FakeElement("button", {
    rect: {
      bottom: 290,
      height: 36,
      left: 390,
      right: 490,
      top: 254,
      width: 100,
    },
  });
  envPicker.setAttribute("data-composer-navigation-target", "environment");
  envPicker.setAttribute("aria-haspopup", "menu");
  envPicker.textContent = "Default";
  env.toolbar.insertBefore(envPicker, env.modelButton);

  env.modelButton.setAttribute("data-model-picker-view-toggle", "true");
  env.modelButton.textContent = "Custom";

  const originalQuery = env.scope.querySelectorAll;
  env.scope.querySelectorAll = (selector) => {
    const items = originalQuery(selector);
    if (selector === "button, [role='button']") {
      return [env.accessButton, competingButton, envPicker, env.modelButton, env.microphoneButton, env.sendButton];
    }
    return items;
  };

  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");
  assert.ok(button);
  assert.equal(button.style.display, "inline-flex");
  assert.equal(env.accessButton.nextElementSibling, button, "permissions navigation target outranks text hints");

  // When the permissions picker is hidden, other navigation targets labeled Default/Custom must not hijack it.
  env.accessButton.visible = false;
  competingButton.visible = false;
  env.emitMutation([{ type: "attributes", target: env.accessButton, attributeName: "hidden" }]);
  await flush(280);
  assert.equal(button.style.display, "none");
});

test("text fallback mounts on localized approval and custom labels without hijacking settings panels", async () => {
  const env = createEnvironment({ enabled: true, apiKeyConfigured: true });
  await flush();
  const button = env.getElementById("codey-prompt-optimize-button");

  for (const label of ["请求批准", "帮我批准", "Approve for me", "要求核准"]) {
    env.accessButton.removeAttribute("data-composer-navigation-target");
    env.accessButton.removeAttribute("aria-label");
    env.accessButton.removeAttribute("title");
    env.accessButton.textContent = label;
    env.emitMutation([{ type: "childList", target: env.toolbar }]);
    await flush(280);
    assert.equal(button.style.display, "inline-flex", `approval fallback label "${label}" should mount`);
    assert.equal(env.accessButton.nextElementSibling, button);
  }

  // Short mode labels ("Custom"/"自定义"/"自訂"/"預設") require composer action context (e.g. model picker) so settings panels cannot hijack them.
  env.modelButton.setAttribute("data-model-picker-view-toggle", "true");
  for (const label of ["Custom", "自定义", "自訂", "預設"]) {
    env.accessButton.removeAttribute("data-composer-navigation-target");
    env.accessButton.removeAttribute("aria-label");
    env.accessButton.removeAttribute("title");
    env.accessButton.textContent = label;
    env.emitMutation([{ type: "childList", target: env.toolbar }]);
    await flush(280);
    assert.equal(button.style.display, "inline-flex", `mode fallback label "${label}" should mount in composer context`);
    assert.equal(env.accessButton.nextElementSibling, button);
  }

  // A standalone settings panel with a Custom/自定义 button still has no composer action context.
  const settingsOnly = createEnvironment({
    enabled: true,
    apiKeyConfigured: true,
    anchors: false,
    composerDom: false,
    settingsPanel: true,
    onlySettingsPanel: true,
  });
  settingsOnly.settingsToneControl.textContent = "自定义";
  await flush();
  assert.equal(settingsOnly.getElementById("codey-prompt-optimize-button"), null);
  assert.equal(settingsOnly.snapshot().hasInput, false);
});



