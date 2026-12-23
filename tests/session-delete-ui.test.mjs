import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

import { FakeElementCore } from "./helpers/fake-element.mjs";

const source = readFileSync(new URL("../public/codey-inject.js", import.meta.url), "utf8");

class FakeMouseEvent {
  constructor(type, init = {}) {
    this.type = type;
    this.bubbles = Boolean(init.bubbles);
    this.cancelable = Boolean(init.cancelable);
    this.composed = Boolean(init.composed);
  }
}

class FakeElement extends FakeElementCore {
  constructor(tagName = "div", attributes = {}) {
    super(tagName, { attributes });
    this.innerHTML = "";
    this.isContentEditable = attributes.contenteditable === "true";
  }

  setAttribute(name, value) {
    super.setAttribute(name, value);
    if (name === "contenteditable") {
      this.isContentEditable = String(value) === "true";
    }
  }

  async click(extra = {}) {
    const event = {
      composedPath: () => [this],
      preventDefault() {},
      stopImmediatePropagation() {},
      stopPropagation() {},
      ...extra,
    };
    await Promise.all((this.listeners.get("click") || []).map((listener) => listener(event)));
  }

  showModal() {
    this.open = true;
  }

  close() {
    this.open = false;
  }

  focus() {}

  getBoundingClientRect() {
    if (this.hasAttribute("data-app-action-sidebar-project-row")) {
      return { bottom: 32, height: 32, left: 0, right: 248, top: 0, width: 248 };
    }
    if (this.getAttribute("aria-label") === "项目操作") {
      return { bottom: 28, height: 24, left: 220, right: 244, top: 4, width: 24 };
    }
    return { bottom: 120, height: 24, left: 220, right: 244, top: 96, width: 24 };
  }

  getClientRects() {
    return [this.getBoundingClientRect()];
  }
}

// The sidebar row menu is a React component. Its props carry the official item
// builders, so the injected icon reaches them through the React fiber that
// React attaches to the row element.
function attachRowFiber(row, { menuItems, outerMenuItems }) {
  let fiber = outerMenuItems
    ? { memoizedProps: { getItems: () => outerMenuItems }, return: null }
    : { memoizedProps: { onContextMenu: () => {} }, return: null };
  if (menuItems) {
    fiber = { memoizedProps: { getItems: () => menuItems }, return: fiber };
  }
  row.__reactFiber$codeyTest = { memoizedProps: { className: "row" }, return: fiber };
}

function loadInjection({
  beforeRun,
  bridge,
  disposeBrowserSidebarConversation,
  menuItems,
  outerMenuItems,
  mouseEvent = FakeMouseEvent,
  directArchiveButton = true,
  sharedRuntime,
  withPinButton = false,
} = {}) {
  const body = new FakeElement("body");
  const documentElement = new FakeElement("html");
  const thread = new FakeElement("div", {
    "data-app-action-sidebar-thread-active": "false",
    "data-app-action-sidebar-thread-id": "local:thread-1",
    "data-app-action-sidebar-thread-title": "待删除会话",
  });
  const actionBar = new FakeElement("div", { class: "flex" });
  const hoverCard = new FakeElement("div", { class: "contents" });
  const pinButton = new FakeElement("button", { "aria-label": "置顶聊天" });
  const archiveTooltip = new FakeElement("span");
  const archiveButton = new FakeElement("button", {
    "aria-label": "归档任务",
    class: "native-thread-action",
  });
  const project = new FakeElement("div", {
    "data-app-action-sidebar-project-id": "/Users/test/workspace",
    "data-app-action-sidebar-project-row": "",
  });
  const projectActionButton = new FakeElement("button", {
    "aria-label": "项目操作",
    class: "native-project-action",
  });
  const tasksSection = new FakeElement("section", {
    "data-app-action-sidebar-section": "",
    "data-app-action-sidebar-section-heading": "Tasks",
  });
  const tasksTitleRow = new FakeElement("div");
  const tasksTitleLabel = new FakeElement("div");
  const tasksTitleLabelInner = new FakeElement("div");
  const tasksToggle = new FakeElement("button", {
    "data-app-action-sidebar-section-toggle": "",
  });
  const tasksActionBar = new FakeElement("div");
  const tasksOptionsButton = new FakeElement("button", {
    "aria-label": "任务侧边栏选项",
    class: "native-tasks-header-action",
  });
  const newTaskButton = new FakeElement("button", {
    "aria-label": "新建任务",
    class: "native-tasks-header-action",
  });
  body.appendChild(thread);
  body.appendChild(project);
  body.appendChild(tasksSection);
  if (directArchiveButton) {
    thread.appendChild(hoverCard);
    hoverCard.appendChild(actionBar);
    if (withPinButton) actionBar.appendChild(pinButton);
    actionBar.appendChild(archiveButton);
  } else {
    thread.appendChild(actionBar);
    actionBar.appendChild(archiveTooltip);
    archiveTooltip.appendChild(archiveButton);
  }
  project.appendChild(projectActionButton);
  tasksSection.appendChild(tasksTitleRow);
  tasksTitleRow.append(tasksTitleLabel, tasksActionBar);
  tasksTitleLabel.appendChild(tasksTitleLabelInner);
  tasksTitleLabelInner.appendChild(tasksToggle);
  tasksActionBar.append(tasksOptionsButton, newTaskButton);

  if (menuItems || outerMenuItems) attachRowFiber(thread, { menuItems, outerMenuItems });
  const dispatched = [];
  thread.dispatchEvent = (event) => {
    dispatched.push(event);
    return true;
  };

  const placeholder = new FakeElement();
  const bridgeCalls = [];
  const timers = new Map();
  let nextTimerId = 0;
  let nowMs = 1_700_000_000_000;
  const location = { pathname: "/", reload() {}, search: "" };
  const documentListeners = new Map();
  const windowListeners = new Map();
  const addTrackedListener = (map, type, listener, options) => {
    const entries = map.get(type) || [];
    entries.push({
      capture: options === true || Boolean(options?.capture),
      listener,
    });
    map.set(type, entries);
  };
  const removeTrackedListener = (map, type, listener) => {
    const entries = map.get(type);
    if (!entries) return;
    if (!listener) {
      map.delete(type);
      return;
    }
    map.set(type, entries.filter((entry) => entry.listener !== listener));
  };
  const document = {
    activeElement: null,
    body,
    documentElement,
    addEventListener(type, listener, options) {
      addTrackedListener(documentListeners, type, listener, options);
    },
    createElement(tagName) {
      return new FakeElement(tagName);
    },
    getElementById(id) {
      if (["codey-injected-style", "codey-settings-button", "codey-message-toolbar"].includes(id)) {
        return placeholder;
      }
      return [...body.querySelectorAll("[id]"), ...documentElement.querySelectorAll("[id]")]
        .find((element) => element.id === id || element.getAttribute("id") === id) || null;
    },
    querySelector(selector) {
      return this.querySelectorAll(selector)[0] || null;
    },
    querySelectorAll(selector) {
      if (selector === "[data-app-action-sidebar-thread-id][data-app-action-sidebar-thread-title]") {
        return body
          .querySelectorAll("[data-app-action-sidebar-thread-id]")
          .filter((element) => element.hasAttribute("data-app-action-sidebar-thread-title"));
      }
      if (selector === '[data-app-action-sidebar-thread-active="true"]') {
        return body.querySelectorAll("[data-app-action-sidebar-thread-id]")
          .filter((element) => element.getAttribute("data-app-action-sidebar-thread-active") === "true");
      }
      if (selector === "[data-app-action-sidebar-project-row][data-app-action-sidebar-project-id]") {
        return project.parentElement ? [project] : [];
      }
      if (selector === "[data-app-action-sidebar-section]") {
        return tasksSection.parentElement ? [tasksSection] : [];
      }
      if (selector === "button[aria-label]") {
        return body.querySelectorAll("button").filter((button) => button.hasAttribute("aria-label"));
      }
      if (selector === "button[aria-label], [role=button]") {
        return body.querySelectorAll("button, [role=button]")
          .filter((el) => el.hasAttribute("aria-label") || el.getAttribute("role") === "button");
      }
      if (selector === "button, [role=button], a") {
        return body.querySelectorAll("button, [role=button], a");
      }
      return body.querySelectorAll(selector);
    },
    removeEventListener(type, listener) {
      removeTrackedListener(documentListeners, type, listener);
    },
  };
  const window = {
    __codexSessionDeleteBridge: async (path, payload) => {
      bridgeCalls.push({ path, payload });
      if (bridge) return bridge(path, payload);
      return { status: "ok" };
    },
    addEventListener(type, listener, options) {
      addTrackedListener(windowListeners, type, listener, options);
    },
    clearTimeout(id) { timers.delete(id); },
    dispatchEvent() {},
    innerHeight: 800,
    innerWidth: 1200,
    getComputedStyle(element) {
      return { display: element === actionBar ? "flex" : "inline", position: "static" };
    },
    localStorage: {
      getItem: () => null,
      key: () => null,
      length: 0,
      setItem: () => {},
    },
    removeEventListener(type, listener) {
      removeTrackedListener(windowListeners, type, listener);
    },
    setTimeout(callback, delay = 0) {
      const id = ++nextTimerId;
      if (delay > 1000) timers.set(id, { callback, delay });
      else callback();
      return id;
    },
  };
  if (sharedRuntime) window.__codeySharedRuntime = sharedRuntime;
  window.window = window;
  if (typeof beforeRun === "function") {
    beforeRun({
      actionBar,
      archiveButton,
      archiveTooltip,
      body,
      document,
      hoverCard,
      newTaskButton,
      pinButton,
      project,
      tasksActionBar,
      tasksOptionsButton,
      tasksSection,
      tasksToggle,
      thread,
      window,
    });
  }
  const MutationObserver = class {
    observe() {}
  };
  class CustomEvent {
    constructor(type, init) {
      this.type = type;
      this.detail = init?.detail;
    }
  }
  class ControlledDate extends Date {
    static now() {
      return nowMs;
    }
  }

  const disposedConversations = [];
  const context = vm.createContext({
    __codeyDisposeBrowserSidebarConversation(id) {
      disposedConversations.push(id);
      return disposeBrowserSidebarConversation?.(id);
    },
    Blob,
    atob,
    btoa,
    CustomEvent,
    crypto: { randomUUID: () => "batch-test-id" },
    Date: ControlledDate,
    Error,
    HTMLElement: FakeElement,
    MouseEvent: mouseEvent ?? undefined,
    MutationObserver,
    URL,
    URLSearchParams,
    console,
    document,
    location,
    window,
  });
  vm.runInContext(source, context);
  const dispatchWindowEvent = (type, init = {}) => {
    let defaultPrevented = false;
    let propagationStopped = false;
    let immediateStopped = false;
    const event = {
      type,
      ...init,
      get defaultPrevented() {
        return defaultPrevented;
      },
      preventDefault() {
        defaultPrevented = true;
      },
      stopPropagation() {
        propagationStopped = true;
      },
      stopImmediatePropagation() {
        propagationStopped = true;
        immediateStopped = true;
      },
    };
    for (const { listener } of windowListeners.get(type) || []) {
      if (immediateStopped) break;
      listener(event);
    }
    return {
      defaultPrevented,
      immediateStopped,
      propagationStopped,
    };
  };
  const dispatchDocumentEvent = (type, init = {}) => {
    for (const { listener } of documentListeners.get(type) || []) {
      listener({ type, ...init });
    }
  };
  return {
    actionBar,
    advanceNow(ms) {
      nowMs += ms;
    },
    archiveButton,
    archiveTooltip,
    hoverCard,
    pinButton,
    bridgeCalls,
    context,
    dispatched,
    disposedConversations,
    dispatchDocumentEvent,
    dispatchWindowEvent,
    document,
    documentElement,
    project,
    newTaskButton,
    tasksActionBar,
    tasksOptionsButton,
    tasksSection,
    thread,
    window,
  };
}

const deleteMenuItem = (onSelect) => ({ id: "delete-thread", onSelect });

for (const withPinButton of [false, true]) {
  test(`keeps injected icons inside the native action rail without tooltip wrappers (pin: ${withPinButton})`, () => {
    const runtime = loadInjection({ directArchiveButton: true, withPinButton });
    const exportButton = runtime.thread.querySelector("[data-codey-session-export]");
    const deleteButton = runtime.thread.querySelector("[data-codey-session-delete]");
    assert.deepEqual(runtime.actionBar.children, [
      ...(withPinButton ? [runtime.pinButton] : []),
      exportButton,
      runtime.archiveButton,
      deleteButton,
    ]);
    assert.deepEqual(runtime.hoverCard.children, [runtime.actionBar]);
    assert.equal(runtime.actionBar.getAttribute("data-codey-session-action-row"), "true");
    assert.equal(runtime.hoverCard.hasAttribute("data-codey-session-action-row"), false);
  });
}

test("injects the sidebar delete icon and opens the official permanent delete entry", async () => {
  const calls = [];
  const runtime = loadInjection({
    menuItems: [
      { id: "rename-thread", onSelect: () => calls.push("rename") },
      { id: "archive-thread", onSelect: () => calls.push("archive") },
      deleteMenuItem(() => calls.push("delete")),
    ],
  });
  const exportButton = runtime.thread.querySelector("[data-codey-session-export]");
  const deleteButton = runtime.thread.querySelector("[data-codey-session-delete]");

  assert.ok(deleteButton);
  assert.deepEqual(runtime.actionBar.children, [
    exportButton,
    runtime.archiveButton,
    deleteButton,
  ]);
  assert.equal(deleteButton.getAttribute("aria-label"), "永久删除");
  assert.equal(deleteButton.getAttribute("title"), null);
  assert.equal(deleteButton.getAttribute("class"), "native-thread-action");
  assert.equal(deleteButton.getAttribute("aria-haspopup"), null);
  assert.equal(deleteButton.getAttribute("aria-expanded"), null);
  assert.equal(runtime.thread.querySelectorAll("[data-codey-session-delete]").length, 1);

  await deleteButton.click();

  assert.deepEqual(calls, ["delete"]);
  assert.equal(runtime.document.body.querySelector("[role=dialog]"), null);
  assert.equal(
    runtime.bridgeCalls.some(({ path }) => path === "/session/delete"),
    false,
  );
});

test("native multi-selection deletes through one Codex confirmation and cleans every selected session", async () => {
  let runtime;
  let dialog;
  runtime = loadInjection({
    menuItems: [
      deleteMenuItem(() => {
        dialog = new FakeElement("div", { role: "dialog" });
        const form = dialog.appendChild(new FakeElement("form"));
        form.appendChild(new FakeElement("button", { type: "submit" })).textContent = "Delete";
        runtime.document.body.appendChild(dialog);
      }),
    ],
  });
  runtime.thread.setAttribute("data-app-action-sidebar-thread-selected", "true");
  const second = new FakeElement("div", {
    "data-app-action-sidebar-thread-id": "local:thread-2",
    "data-app-action-sidebar-thread-selected": "true",
  });
  runtime.document.body.appendChild(second);

  await runtime.thread.querySelector("[data-codey-session-delete]").click();
  assert.ok(dialog, "the native delete entry should open the Codex confirmation");
  runtime.dispatchDocumentEvent("submit", { target: dialog.querySelector("form") });
  dialog.remove();
  await Promise.resolve();

  assert.deepEqual(runtime.disposedConversations, ["thread-1", "thread-2"]);
});

test("batch export uses the current installation and selects only matching local rows", async () => {
  const runtime = loadInjection({
    beforeRun({ window, body }) {
      window.showDirectoryPicker = async () => {};
      for (const [id, host, title] of [
        ["thread-1", "local", "重复会话"],
        ["local:thread-2", "local", "另一个项目"],
        ["thread-3", "ssh:other", "远程主机"],
        ["remote:thread-4", "", "远端任务"],
        ["client-new-thread:draft", "local", "草稿"],
      ]) {
        body.appendChild(new FakeElement("div", {
          "data-app-action-sidebar-thread-id": id,
          "data-app-action-sidebar-thread-title": title,
          "data-app-action-sidebar-thread-host-id": host,
        }));
      }
    },
  });
  const button = runtime.tasksSection.querySelector("[data-codey-batch-export]");
  assert.ok(button);
  runtime.window.__codeySessionToolsInstall.dispose();
  vm.runInContext(source, runtime.context);
  await button.click();
  const dialog = runtime.document.body.querySelector("#codey-batch-export");
  const rows = dialog.querySelectorAll("label");
  assert.equal(rows.length, 2);
  const search = dialog.querySelector("input");
  search.value = "项目";
  search.dispatchEvent({ type: "input" });
  assert.deepEqual(rows.map((row) => row.hidden), [true, false]);
  await dialog.querySelector("button").click();
  assert.deepEqual(rows.map((row) => row.querySelector("input").checked), [false, true]);
  runtime.window.__codeySessionToolsInstall.dispose();
  assert.equal(runtime.document.body.querySelector("#codey-batch-export"), null);
});

test("batch export lists loaded local sessions and streams selected files sequentially", async () => {
  const bridgePaths = [];
  const written = [];
  const runtime = loadInjection({
    bridge: async (path) => {
      bridgePaths.push(path);
      if (path === "/session/export/start") {
        return { status: "ready", transferId: "transfer-1", filename: "session.json", size: 4 };
      }
      if (path === "/session/export/chunk") {
        return { status: "ok", offset: 0, nextOffset: 4, data: "dGVzdA==", done: true };
      }
      return { status: "ok" };
    },
  });
  const localSecond = new FakeElement("div", {
    "data-app-action-sidebar-thread-id": "local:session-2",
    "data-app-action-sidebar-thread-title": "第二条会话",
  });
  runtime.document.body.appendChild(localSecond);
  const remote = new FakeElement("div", {
    "data-app-action-sidebar-thread-id": "remote:session-2",
    "data-app-action-sidebar-thread-title": "远端会话",
    "data-app-action-sidebar-thread-kind": "remote",
  });
  runtime.document.body.appendChild(remote);
  runtime.window.showDirectoryPicker = async () => ({
    async getDirectoryHandle() {
      return {
        async getFileHandle(name) {
          return {
            name,
            async createWritable() {
              return {
                async write(bytes) { written.push([...bytes]); },
                async close() {},
                async abort() {},
              };
            },
          };
        },
      };
    },
  });

  runtime.window.__codeySessionToolsInstall.openBatchExport();
  const dialog = runtime.document.body.querySelector("#codey-batch-export");
  assert.ok(dialog);
  const rows = dialog.querySelectorAll("label");
  assert.equal(rows.length, 2, "remote rows are excluded from local export");
  const selectAll = dialog.querySelectorAll("button")[0];
  await selectAll.click();
  const save = dialog.querySelectorAll("button").at(-1);
  await save.click();

  assert.deepEqual(
    bridgePaths.filter((path) => path === "/session/export/start"),
    ["/session/export/start", "/session/export/start"],
    dialog.querySelector('[role="status"]').textContent,
  );
  assert.deepEqual(written, [
    [116, 101, 115, 116],
    [116, 101, 115, 116],
  ]);
  assert.equal(bridgePaths.filter((path) => path === "/session/export/finish").length, 2);
  assert.deepEqual(bridgePaths.filter((path) => path.startsWith("/session/export/")), [
    "/session/export/start", "/session/export/chunk", "/session/export/finish",
    "/session/export/start", "/session/export/chunk", "/session/export/finish",
  ]);
  assert.equal(dialog.querySelector("section").querySelector("p").hidden, true);
  assert.equal(save.disabled, true);
});

test("batch export cleans partial files, aborts transfer on failure, and allows retrying failed items", async () => {
  const bridgeCalls = [];
  const removedEntries = [];
  let writerAborts = 0;
  let secondAttempts = 0;
  const runtime = loadInjection({
    bridge: async (path, payload) => {
      bridgeCalls.push({ path, payload });
      if (path === "/session/export/start") {
        const sid = payload.sessionId;
        return { status: "ready", transferId: `tx-${sid}`, filename: `${sid}.json`, size: 4 };
      }
      if (path === "/session/export/chunk") {
        if (payload.transferId === "tx-session-2") {
          secondAttempts += 1;
          if (secondAttempts === 1) {
            throw new Error("simulated chunk failure");
          }
        }
        return { status: "ok", offset: 0, nextOffset: 4, data: "dGVzdA==", done: true };
      }
      return { status: "ok" };
    },
  });
  runtime.document.body.appendChild(
    new FakeElement("div", {
      "data-app-action-sidebar-thread-id": "local:session-2",
      "data-app-action-sidebar-thread-title": "第二条会话",
    }),
  );
  runtime.window.showDirectoryPicker = async () => ({
    async getDirectoryHandle() {
      return {
        async getFileHandle(name) {
          return {
            name,
            async createWritable() {
              return {
                async write() {},
                async close() {},
                async abort() { writerAborts += 1; },
              };
            },
          };
        },
        async removeEntry(name) {
          removedEntries.push(name);
        },
      };
    },
  });

  runtime.window.__codeySessionToolsInstall.openBatchExport();
  const dialog = runtime.document.body.querySelector("#codey-batch-export");
  assert.ok(dialog);
  const selectAll = dialog.querySelectorAll("button")[0];
  await selectAll.click();
  const save = dialog.querySelectorAll("button").at(-1);
  await save.click();

  assert.equal(writerAborts, 1, "failed item writable should be aborted");
  assert.deepEqual(removedEntries, ["2-session-2.json"], "partial file should be removed");
  assert.deepEqual(
    bridgeCalls.filter((c) => c.path === "/session/export/abort").map((c) => c.payload.transferId),
    ["tx-session-2"],
  );
  const checkboxes = dialog.querySelectorAll("label").map((row) => row.querySelector("input"));
  assert.equal(checkboxes[0].checked, false, "saved item should be unchecked");
  assert.equal(checkboxes[1].checked, true, "failed item should remain checked for retry");

  await save.click();
  assert.equal(bridgeCalls.filter((c) => c.path === "/session/export/finish").length, 2);
});

test("batch export keeps a committed file when temporary transfer cleanup fails", async () => {
  const actions = [];
  const runtime = loadInjection({
    bridge: async (path) => {
      if (path === "/session/export/start") {
        return { status: "ready", transferId: "tx", filename: "done.json", size: 4 };
      }
      if (path === "/session/export/chunk") {
        return { status: "ok", offset: 0, nextOffset: 4, data: "dGVzdA==", done: true };
      }
      if (!path.startsWith("/session/export/")) return { status: "ok" };
      actions.push(path);
      if (path === "/session/export/finish") throw new Error("lost response");
      return { status: "failed", message: "permission denied" };
    },
  });
  runtime.window.showDirectoryPicker = async () => ({
    async getDirectoryHandle() {
      return {
        async getFileHandle(name) {
          return {
            name,
            async createWritable() {
              return { async write() {}, async close() { actions.push("close"); } };
            },
          };
        },
        async removeEntry() { actions.push("remove file"); },
      };
    },
    async removeEntry() { actions.push("remove folder"); },
  });
  runtime.window.__codeySessionToolsInstall.openBatchExport(runtime.thread);
  const dialog = runtime.document.body.querySelector("#codey-batch-export");
  const save = dialog.querySelectorAll("button").at(-1);
  await save.click();
  assert.deepEqual(actions, ["close", "/session/export/finish", "/session/export/abort"]);
  assert.match(dialog.querySelector("small").textContent, /已保存.*清理失败.*permission denied/);
  assert.equal(dialog.querySelector("label").querySelector("input").checked, false);
  assert.equal(save.disabled, true);
});

test("batch export removes the destination folder when every item fails", async () => {
  const removedFolders = [];
  const runtime = loadInjection({
    bridge: async (path) => {
      if (path === "/session/export/start") {
        return { status: "ready", transferId: "tx-failed", filename: "failed.json", size: 4 };
      }
      if (path === "/session/export/chunk") throw new Error("simulated export failure");
      return { status: "ok" };
    },
  });
  runtime.window.showDirectoryPicker = async () => ({
    async getDirectoryHandle() {
      return {
        async getFileHandle(name) {
          return {
            name,
            async createWritable() {
              return {
                async write() {},
                async close() {},
                async abort() {},
              };
            },
          };
        },
        async removeEntry() {},
      };
    },
    async removeEntry(name) {
      removedFolders.push(name);
    },
  });

  runtime.window.__codeySessionToolsInstall.openBatchExport();
  const dialog = runtime.document.body.querySelector("#codey-batch-export");
  await dialog.querySelectorAll("button")[0].click();
  await dialog.querySelectorAll("button").at(-1).click();

  assert.equal(removedFolders.length, 1);
  assert.match(removedFolders[0], /^Codey-\d{4}-\d{2}-\d{2}-batch-test-id$/);
});

test("batch export reports when an all-failed destination folder cannot be removed", async () => {
  const runtime = loadInjection({
    bridge: async (path) => {
      if (path === "/session/export/start") {
        return { status: "ready", transferId: "tx-failed", filename: "failed.json", size: 4 };
      }
      if (path === "/session/export/chunk") throw new Error("simulated export failure");
      return { status: "ok" };
    },
  });
  runtime.window.showDirectoryPicker = async () => ({
    async getDirectoryHandle() {
      return {
        async getFileHandle(name) {
          return {
            name,
            async createWritable() {
              return { async write() {}, async close() {}, async abort() {} };
            },
          };
        },
        async removeEntry() {},
      };
    },
    async removeEntry() {
      throw new Error("simulated folder cleanup failure");
    },
  });

  runtime.window.__codeySessionToolsInstall.openBatchExport();
  const dialog = runtime.document.body.querySelector("#codey-batch-export");
  await dialog.querySelectorAll("button")[0].click();
  await dialog.querySelectorAll("button").at(-1).click();

  assert.equal(
    dialog.querySelector('[role="status"]').textContent,
    "导出全部失败，导出文件夹未能自动清理",
  );
});

test("batch export preserves a directory picker error in the dialog status", async () => {
  const runtime = loadInjection();
  runtime.window.showDirectoryPicker = async () => {
    throw new Error("simulated directory permission failure");
  };

  runtime.window.__codeySessionToolsInstall.openBatchExport();
  const dialog = runtime.document.body.querySelector("#codey-batch-export");
  await dialog.querySelectorAll("button")[0].click();
  await dialog.querySelectorAll("button").at(-1).click();

  assert.equal(
    dialog.querySelector('[role="status"]').textContent,
    "simulated directory permission failure",
  );
});

test("batch export opens via Shift+click and stops active work and removes dialog on dispose", async () => {
  const startedIds = [];
  const actions = [];
  let signalRead;
  const reading = new Promise((resolve) => { signalRead = resolve; });
  let releaseChunk;
  const chunkGate = new Promise((resolve) => { releaseChunk = resolve; });
  const runtime = loadInjection({
    bridge: async (path, payload) => {
      if (path === "/session/export/start") {
        startedIds.push(payload.sessionId);
        return { status: "ready", transferId: `tx-${payload.sessionId}`, filename: `${payload.sessionId}.json`, size: 4 };
      }
      if (path === "/session/export/chunk") {
        signalRead();
        await chunkGate;
        return { status: "ok", offset: 0, nextOffset: 4, data: "dGVzdA==", done: true };
      }
      return { status: "ok" };
    },
  });
  runtime.document.body.appendChild(
    new FakeElement("div", {
      "data-app-action-sidebar-thread-id": "local:session-2",
      "data-app-action-sidebar-thread-title": "第二条会话",
    }),
  );
  runtime.window.showDirectoryPicker = async () => ({
    async getDirectoryHandle() {
      return {
        async getFileHandle(name) {
          return {
            name,
            async createWritable() {
              return {
                async write() { actions.push("write"); },
                async close() { actions.push("close"); },
                async abort() { actions.push("abort"); },
              };
            },
          };
        },
        async removeEntry() { actions.push("remove file"); },
      };
    },
    async removeEntry() { actions.push("remove folder"); },
  });

  const exportBtn = runtime.thread.querySelector("[data-codey-session-export]");
  await exportBtn.click({ shiftKey: true });
  const dialog = runtime.document.body.querySelector("#codey-batch-export");
  assert.ok(dialog, "Shift+click on single export button should open batch export dialog");
  const selectAll = dialog.querySelectorAll("button")[0];
  await selectAll.click();
  const save = dialog.querySelectorAll("button").at(-1);
  const savePromise = save.click();
  await reading;

  runtime.window.__codeySessionToolsInstall.dispose();
  assert.equal(runtime.document.body.querySelector("#codey-batch-export"), null, "dispose removes dialog");
  releaseChunk();
  await savePromise;
  assert.deepEqual(startedIds, ["thread-1"], "dispose stops queue before starting second item");
  assert.deepEqual(actions, ["abort", "remove file", "remove folder"]);
  assert.ok(runtime.bridgeCalls.some(({ path }) => path === "/session/export/abort"));
});

test("reads the delete entry from the nearest row menu, including submenus", async () => {
  const calls = [];
  const runtime = loadInjection({
    menuItems: [
      { id: "archive-thread", onSelect: () => calls.push("archive") },
      {
        id: "move-thread-to-project",
        submenu: [
          { id: "remove-thread-from-project", onSelect: () => calls.push("remove") },
          deleteMenuItem(() => calls.push("inner-delete")),
        ],
      },
    ],
    outerMenuItems: [deleteMenuItem(() => calls.push("outer-delete"))],
  });

  await runtime.thread.querySelector("[data-codey-session-delete]").click();

  assert.deepEqual(calls, ["inner-delete"]);
});

test("awaits the official menu and ignores repeated clicks while it loads", async () => {
  const calls = [];
  let resolveItems;
  const menuItems = new Promise((resolve) => { resolveItems = resolve; });
  const runtime = loadInjection({ menuItems });
  const button = runtime.thread.querySelector("[data-codey-session-delete]");

  const firstClick = button.click();
  assert.equal(button.disabled, true);
  await button.click();
  resolveItems([deleteMenuItem(() => calls.push("delete"))]);
  await firstClick;

  assert.deepEqual(calls, ["delete"]);
  assert.equal(button.disabled, false);
  assert.equal(runtime.dispatched.length, 0);
  assert.equal(runtime.bridgeCalls.some(({ path }) => path === "/session/delete"), false);
});

test("handles an asynchronous menu failure and allows retrying", async () => {
  const runtime = loadInjection({ menuItems: Promise.reject(new Error("menu unavailable")) });
  const button = runtime.thread.querySelector("[data-codey-session-delete]");

  await button.click();

  assert.equal(button.disabled, false);
  assert.equal(runtime.dispatched.length, 0);
  assert.equal(runtime.documentElement.querySelector("#codey-runtime-toast").dataset.tone, "error");
  let selected = false;
  attachRowFiber(runtime.thread, { menuItems: [deleteMenuItem(() => { selected = true; })] });
  await button.click();
  assert.equal(selected, true);
});

test("reports a failed official delete action without opening the context menu", async () => {
  const runtime = loadInjection({
    menuItems: [deleteMenuItem(async () => { throw new Error("dialog unavailable"); })],
  });
  const button = runtime.thread.querySelector("[data-codey-session-delete]");

  await button.click();

  assert.equal(button.disabled, false);
  assert.equal(runtime.dispatched.length, 0);
  assert.match(runtime.documentElement.querySelector("#codey-runtime-toast").textContent, /请重试/);
});

test("reports a missing delete entry without opening the official context menu", async () => {
  const runtime = loadInjection({
    menuItems: [{ id: "archive-thread", onSelect: () => {} }],
  });

  await runtime.thread.querySelector("[data-codey-session-delete]").click();

  assert.equal(runtime.dispatched.length, 0);
  assert.equal(runtime.documentElement.querySelector("#codey-runtime-toast").dataset.tone, "error");
  assert.equal(
    runtime.bridgeCalls.some(({ path }) => path === "/session/delete"),
    false,
  );
});

test("reports a missing official entry instead of deleting on its own", async () => {
  const runtime = loadInjection({ mouseEvent: null });

  await runtime.thread.querySelector("[data-codey-session-delete]").click();

  const toast = runtime.documentElement.querySelector("#codey-runtime-toast");
  assert.ok(toast);
  assert.match(toast.textContent, /永久删除/);
  assert.equal(toast.dataset.tone, "error");
  assert.equal(runtime.dispatched.length, 0);
  assert.equal(
    runtime.bridgeCalls.some(({ path }) => path === "/session/delete"),
    false,
  );
});

test("mounting multiple sidebar thread rows reuses wrapper placement without per-row style recalculations", () => {
  const runtime = loadInjection({ directArchiveButton: true });
  let styleReads = 0;
  runtime.window.getComputedStyle = () => {
    styleReads += 1;
    return { display: "flex", position: "static" };
  };

  const rows = Array.from({ length: 12 }, (_, index) => {
    const row = new FakeElement("div", {
      "data-app-action-sidebar-thread-active": index === 0 ? "true" : "false",
      "data-app-action-sidebar-thread-id": `local:batch-thread-${index}`,
      "data-app-action-sidebar-thread-title": `会话 ${index}`,
    });
    const hoverCard = new FakeElement("div", { class: "contents" });
    const actionBar = new FakeElement("div", { class: "flex" });
    const archiveButton = new FakeElement("button", {
      "aria-label": "归档任务",
      class: "native-thread-action",
    });
    row.appendChild(hoverCard);
    hoverCard.appendChild(actionBar);
    actionBar.appendChild(archiveButton);
    runtime.document.body.appendChild(row);
    runtime.window.__codeyInstallSessionDeleteButtons(row);
    return { actionBar, archiveButton, row };
  });

  assert.equal(styleReads, 0);
  for (const { actionBar, archiveButton, row } of rows) {
    const deleteButton = row.querySelector("[data-codey-session-delete]");
    assert.ok(deleteButton);
    assert.deepEqual(actionBar.children, [archiveButton, deleteButton]);
    assert.equal(actionBar.getAttribute("data-codey-session-action-row"), "true");
  }
});

function appendBrowserWebview(body, conversationId, tabId = "tab-1", { tagContainer = false } = {}) {
  const container = new FakeElement("div", tagContainer
    ? { "data-browser-sidebar-conversation-id": conversationId }
    : {});
  const webview = new FakeElement("webview", {
    "data-browser-sidebar-browser-tab-id": tabId,
    "data-browser-sidebar-conversation-id": conversationId,
    src: "https://localhost:3000",
  });
  webview.src = "https://localhost:3000";
  webview.mutedCalls = [];
  webview.stopped = 0;
  webview.loadedUrls = [];
  webview.setAudioMuted = (muted) => webview.mutedCalls.push(muted);
  webview.stop = () => { webview.stopped += 1; };
  webview.loadURL = (url) => webview.loadedUrls.push(url);
  const overlay = new FakeElement("div", {
    "data-browser-sidebar-cursor-overlay-host": `${conversationId}:${tabId}`,
  });
  container.append(webview, overlay);
  body.appendChild(container);
  return { container, overlay, webview };
}

test("destroys and removes residual browser <webview> elements on single and batch session deletion", async () => {
  const runtime = loadInjection({
    menuItems: [
      deleteMenuItem(() => {
        // Direct delete removes the thread row without mounting a dialog.
        runtime.thread.remove();
      }),
    ],
  });
  const targetBrowser = appendBrowserWebview(runtime.document.body, "thread-1", "tab-a");
  const survivorBrowser = appendBrowserWebview(runtime.document.body, "thread-keep", "tab-b");

  await runtime.thread.querySelector("[data-codey-session-delete]").click();
  await Promise.resolve();

  assert.deepEqual(targetBrowser.webview.mutedCalls, [true]);
  assert.equal(targetBrowser.webview.stopped, 1);
  assert.equal(targetBrowser.webview.src, "about:blank");
  assert.equal(targetBrowser.webview.parentElement, null);
  assert.equal(survivorBrowser.webview.parentElement, survivorBrowser.container);
  assert.equal(survivorBrowser.webview.stopped, 0);
  assert.deepEqual(runtime.disposedConversations, ["thread-1"]);

  // Batch DeleteThreadDialog confirmation cleans up all deleted threads while sparing cancelled ones.
  const batchA = appendBrowserWebview(runtime.document.body, "batch-1", "tab-1");
  const batchB = appendBrowserWebview(runtime.document.body, "batch-2", "tab-2", { tagContainer: true });
  const dialog = new FakeElement("div", { role: "dialog" });
  dialog.__reactFiber$test = {
    memoizedProps: {},
    return: {
      memoizedProps: {
        threads: [
          { hostId: "local", threadId: "local:batch-1" },
          { hostId: "local", threadId: "batch-2" },
        ],
      },
      type: function DeleteThreadDialog() {},
    },
  };
  const form = dialog.appendChild(new FakeElement("form"));
  const cancelBtn = form.appendChild(new FakeElement("button", { type: "button" }));
  cancelBtn.textContent = "Cancel";
  const confirmBtn = form.appendChild(new FakeElement("button", { type: "submit" }));
  confirmBtn.textContent = "Delete";
  runtime.document.body.appendChild(dialog);

  // Clicking Cancel closes the dialog without touching any webviews.
  runtime.dispatchDocumentEvent("click", { target: cancelBtn });
  dialog.remove();
  await Promise.resolve();
  assert.equal(batchA.webview.parentElement, batchA.container);
  assert.equal(batchB.container.parentElement, runtime.document.body);
  assert.deepEqual(runtime.disposedConversations, ["thread-1"]);

  // Submitting the DeleteThreadDialog form destroys all batch threads' webviews once the dialog closes.
  runtime.document.body.appendChild(dialog);
  runtime.dispatchDocumentEvent("submit", { target: form });
  dialog.remove();
  await Promise.resolve();

  assert.equal(batchA.webview.parentElement, null);
  assert.equal(batchB.webview.parentElement, null);
  assert.equal(batchB.container.parentElement, null);
  assert.equal(batchA.webview.stopped, 1);
  assert.equal(batchB.webview.stopped, 1);
  assert.equal(survivorBrowser.webview.parentElement, survivorBrowser.container);
  assert.deepEqual(runtime.disposedConversations, ["thread-1", "batch-1", "batch-2"]);
});

test("cleanupDeletedSessionWebviews purges internal browser sidebar state for normalized conversation ids even when DOM webview is absent or hook throws", () => {
  const runtime = loadInjection({
    disposeBrowserSidebarConversation(id) {
      if (id === "conv-throw") throw new Error("sidebar store error");
    },
  });
  const mountedBrowser = appendBrowserWebview(runtime.document.body, "conv-mounted", "tab-1");
  const survivorBrowser = appendBrowserWebview(runtime.document.body, "conv-keep", "tab-2");

  assert.equal(runtime.window.__codeyCleanupDeletedSessionWebviews(["", "   ", null]), 0);
  assert.deepEqual(runtime.disposedConversations, []);

  const removedCount = runtime.window.__codeyCleanupDeletedSessionWebviews([
    "local:conv-throw",
    "local:conv-mounted",
    "conv-mounted",
    "local:conv-headless",
  ]);

  assert.equal(removedCount, 1);
  assert.equal(mountedBrowser.webview.stopped, 1);
  assert.equal(mountedBrowser.webview.parentElement, null);
  assert.equal(survivorBrowser.webview.parentElement, survivorBrowser.container);
  assert.deepEqual(runtime.disposedConversations, [
    "conv-throw",
    "conv-mounted",
    "conv-headless",
  ]);
});

test("native CJK handling receives marked keys and Codey protects only unmarked composition events", () => {
  const runtime = loadInjection();
  const composer = new FakeElement("div", {
    class: "ProseMirror",
    contenteditable: "true",
    role: "textbox",
  });
  runtime.document.body.appendChild(composer);

  // Codex handles marked composition events in the editor and question panel.
  runtime.dispatchWindowEvent("compositionstart", { target: composer });
  const composingEnter = runtime.dispatchWindowEvent("keydown", {
    isComposing: true,
    key: "Enter",
    keyCode: 13,
    target: composer,
  });
  assert.equal(composingEnter.defaultPrevented, false);
  assert.equal(composingEnter.propagationStopped, false);

  const composingEscape = runtime.dispatchWindowEvent("keydown", {
    isComposing: true,
    key: "Escape",
    keyCode: 27,
    target: composer,
  });
  assert.equal(composingEscape.defaultPrevented, false);
  assert.equal(composingEscape.propagationStopped, false);

  // Chromium can report only keyCode 229.
  const key229Enter = runtime.dispatchWindowEvent("keydown", {
    code: "Enter",
    isComposing: false,
    key: "Process",
    keyCode: 229,
    target: composer,
  });
  assert.equal(key229Enter.defaultPrevented, false);
  assert.equal(key229Enter.propagationStopped, false);

  for (const key of ["Enter", "Escape"]) {
    const unmarked = runtime.dispatchWindowEvent("keydown", { key, target: composer });
    assert.equal(unmarked.defaultPrevented, true);
    assert.equal(unmarked.immediateStopped, true);
  }

  // 3. Within 60ms after compositionend, trailing Enter is blocked once; subsequent Enter passes through.
  runtime.dispatchWindowEvent("compositionend", { target: composer });
  runtime.advanceNow(35);
  const postEndEnter = runtime.dispatchWindowEvent("keydown", {
    isComposing: false,
    key: "Enter",
    keyCode: 13,
    target: composer,
  });
  assert.equal(postEndEnter.defaultPrevented, true);
  assert.equal(postEndEnter.immediateStopped, true);

  const secondNormalEnter = runtime.dispatchWindowEvent("keydown", {
    isComposing: false,
    key: "Enter",
    keyCode: 13,
    target: composer,
  });
  assert.equal(secondNormalEnter.defaultPrevented, false);
  assert.equal(secondNormalEnter.propagationStopped, false);

  runtime.dispatchWindowEvent("compositionend", { target: composer });
  runtime.dispatchWindowEvent("keydown", { key: "Shift", target: composer });
  const postEndEscape = runtime.dispatchWindowEvent("keydown", { key: "Escape", target: composer });
  assert.equal(postEndEscape.defaultPrevented, true);
  assert.equal(postEndEscape.immediateStopped, true);

  // After 60 ms normal keys pass through untouched.
  runtime.dispatchWindowEvent("compositionstart", { target: composer });
  runtime.dispatchWindowEvent("compositionend", { target: composer });
  runtime.advanceNow(85);
  const lateEscape = runtime.dispatchWindowEvent("keydown", {
    isComposing: false,
    key: "Escape",
    keyCode: 27,
    target: composer,
  });
  assert.equal(lateEscape.defaultPrevented, false);
  assert.equal(lateEscape.propagationStopped, false);
});

test("ordinary Enter skips unrelated buttons and leaves native recording handlers in charge", () => {
  const runtime = loadInjection();
  const { body } = runtime.document;
  let inspections = 0;
  for (let i = 0; i < 300; i += 1) {
    const button = body.appendChild(new FakeElement("button", { "aria-label": `action ${i}` }));
    Object.defineProperty(button, "__reactFiber$test", {
      enumerable: true, get() { inspections += 1; return null; },
    });
  }
  const composer = body.appendChild(new FakeElement("textarea"));
  const enter = (target) => runtime.dispatchWindowEvent("keydown", { key: "Enter", target });
  assert.equal(enter(composer).defaultPrevented, false);
  assert.equal(inspections, 0);

  const bar = body.appendChild(new FakeElement("div", { "data-dictation-recording-controls": "" }));
  bar.__reactFiber$test = { memoizedProps: {}, return: { memoizedProps: { sendButton: {}, onSubmitRecording() {} } } };
  bar.appendChild(new FakeElement("button", { "data-dictation-button": "dictating" }));
  const send = bar.appendChild(new FakeElement("button", { "aria-busy": "false", "aria-label": "Transcribe and send" }));
  let clicks = 0;
  send.addEventListener("click", () => { clicks += 1; });
  assert.equal(enter(bar).defaultPrevented, false);
  assert.equal(enter(composer).defaultPrevented, false);
  assert.equal(clicks, 0);
});

test("prevents Enter on focused dictation Cancel button from discarding voice and triggers Transcribe and send when ready", () => {
  const runtime = loadInjection();
  const dictationBar = runtime.document.body.appendChild(new FakeElement("div"));
  const cancelButton = dictationBar.appendChild(new FakeElement("button", {
    "aria-label": "Cancel",
  }));
  let cancelClicks = 0;
  cancelButton.addEventListener("click", () => { cancelClicks += 1; });

  const submitButton = dictationBar.appendChild(new FakeElement("button", {
    "aria-busy": "true",
    "aria-label": "Transcribe and send",
  }));
  let submitClicks = 0;
  submitButton.addEventListener("click", () => { submitClicks += 1; });
  runtime.document.activeElement = cancelButton;

  // While transcribing (aria-busy="true" and Cancel autoFocused), Enter must NOT cancel or double-submit.
  const busyEnter = runtime.dispatchWindowEvent("keydown", {
    key: "Enter",
    keyCode: 13,
    target: cancelButton,
  });
  assert.equal(busyEnter.defaultPrevented, true);
  assert.equal(busyEnter.immediateStopped, true);
  assert.equal(cancelClicks, 0);
  assert.equal(submitClicks, 0);

  // Once ready (not busy, enabled), pressing Enter on Cancel or composer submits instead of cancelling.
  submitButton.setAttribute("aria-busy", "false");
  submitButton.setAttribute("aria-label", "转录并发送");
  const readyEnter = runtime.dispatchWindowEvent("keydown", {
    key: "Enter",
    keyCode: 13,
    target: cancelButton,
  });
  assert.equal(readyEnter.defaultPrevented, true);
  assert.equal(readyEnter.immediateStopped, true);
  assert.equal(cancelClicks, 0);
  assert.equal(submitClicks, 1);
});

test("findArchiveControl installs export and delete buttons in zh-TW/zh-HK (including unarchive titles mentioning pin) without matching Pin", () => {
  for (const [pinLabel, archiveLabel] of [
    ["釘選對話", "封存對話"],
    ["固定對話", "取消封存 釘選功能測試"],
  ]) {
    const runtime = loadInjection({
      withPinButton: true,
      beforeRun({ archiveButton, pinButton }) {
        pinButton.setAttribute("aria-label", pinLabel);
        archiveButton.setAttribute("aria-label", archiveLabel);
      },
    });
    const exportButton = runtime.thread.querySelector("[data-codey-session-export]");
    const deleteButton = runtime.thread.querySelector("[data-codey-session-delete]");
    assert.ok(exportButton, `expected export button for "${archiveLabel}"`);
    assert.ok(deleteButton, `expected delete button for "${archiveLabel}"`);
    assert.deepEqual(runtime.actionBar.children, [
      runtime.pinButton,
      exportButton,
      runtime.archiveButton,
      deleteButton,
    ]);
  }
});

test("findArchiveControl identifies Archive in arbitrary locales via semantic attributes, 545555 ep Fiber, archived actions Fiber, and intl message IDs without leaking TaskRowLayout.onArchive onto Pin", () => {
  // 1. Real 545555 TaskRowLayout + ifdJ.z (Pin) + ep (Archive) Fiber structure in Japanese.
  const fiberRuntime = loadInjection({
    withPinButton: true,
    beforeRun({ archiveButton, pinButton, thread }) {
      pinButton.setAttribute("aria-label", "チャットを固定");
      archiveButton.setAttribute("aria-label", "チャットをアーカイブ");
      const taskRowLayoutFiber = {
        memoizedProps: {
          archiveAriaLabel: "チャットをアーカイブ",
          dataAttributes: { "data-app-action-sidebar-thread-row": "" },
          indicatorHoverNode: {},
          onArchive: () => {},
          statusState: { type: "idle" },
        },
        return: null,
        stateNode: null,
      };
      const threadDomFiber = {
        memoizedProps: {},
        return: taskRowLayoutFiber,
        stateNode: thread,
      };
      // Pin button sits inside ifdJ.z ({ isPinned, onPin, onUnpin }) below TaskRowLayout.
      pinButton.__reactFiber$test = {
        memoizedProps: { "aria-label": "チャットを固定" },
        return: {
          memoizedProps: { isPinned: false, onPin: () => {}, onUnpin: () => {} },
          return: threadDomFiber,
        },
      };
      // Archive button sits inside ep ({ onArchive, archiveAriaLabel, useStableTrailingRail }).
      archiveButton.__reactFiber$test = {
        memoizedProps: { "aria-label": "チャットをアーカイブ" },
        return: {
          memoizedProps: { className: "trailing" },
          return: {
            memoizedProps: {
              archiveAriaLabel: "チャットをアーカイブ",
              onArchive: () => {},
              useStableTrailingRail: true,
            },
            return: threadDomFiber,
          },
        },
      };
    },
  });
  assert.deepEqual(fiberRuntime.actionBar.children, [
    fiberRuntime.pinButton,
    fiberRuntime.thread.querySelector("[data-codey-session-export]"),
    fiberRuntime.archiveButton,
    fiberRuntime.thread.querySelector("[data-codey-session-delete]"),
  ]);

  // 2. Archived row gBBY.q actions Fiber (`thread-unarchive-action`) in German.
  const unarchiveRuntime = loadInjection({
    beforeRun({ archiveButton }) {
      archiveButton.setAttribute("aria-label", "Chat wiederherstellen");
      archiveButton.__reactFiber$test = {
        key: "thread-unarchive-action",
        memoizedProps: { "aria-label": "Chat wiederherstellen" },
        return: {
          memoizedProps: {
            actions: [
              { id: "thread-unarchive-action", ariaLabel: "Chat wiederherstellen", onClick: () => {} },
            ],
          },
          return: null,
        },
      };
    },
  });
  assert.ok(unarchiveRuntime.thread.querySelector("[data-codey-session-export]"));
  assert.ok(unarchiveRuntime.thread.querySelector("[data-codey-session-delete]"));

  // 3. Semantic attribute (`data-testid`) and shared runtime intl ID (`sidebarElectron.archiveThread`).
  const attrRuntime = loadInjection({
    withPinButton: true,
    beforeRun({ archiveButton, pinButton }) {
      pinButton.setAttribute("aria-label", "Anheften");
      archiveButton.setAttribute("aria-label", "Archivieren");
      archiveButton.setAttribute("data-testid", "archive-thread");
    },
  });
  assert.deepEqual(attrRuntime.actionBar.children, [
    attrRuntime.pinButton,
    attrRuntime.thread.querySelector("[data-codey-session-export]"),
    attrRuntime.archiveButton,
    attrRuntime.thread.querySelector("[data-codey-session-delete]"),
  ]);

  const intlRuntime = loadInjection({
    withPinButton: true,
    sharedRuntime: {
      reactInternalGraphIncludes(element, predicate) {
        return element.getAttribute("aria-label") === "Archivieren"
          && predicate("sidebarElectron.archiveThread");
      },
    },
    beforeRun({ archiveButton, pinButton }) {
      pinButton.setAttribute("aria-label", "Anheften");
      archiveButton.setAttribute("aria-label", "Archivieren");
    },
  });
  assert.deepEqual(intlRuntime.actionBar.children, [
    intlRuntime.pinButton,
    intlRuntime.thread.querySelector("[data-codey-session-export]"),
    intlRuntime.archiveButton,
    intlRuntime.thread.querySelector("[data-codey-session-delete]"),
  ]);
});

test("findArchiveControl supports safe trailing action-slot fallback in arbitrary locales and rejects Pin-only, Confirm, and menu buttons", () => {
  // Trailing action slot (545555 `q` / `ep` structure) with Japanese label and no Fiber.
  const trailingRuntime = loadInjection({
    beforeRun({ actionBar, archiveButton, thread }) {
      actionBar.setAttribute(
        "class",
        "actionSlot-abc123 absolute end-0 top-0 z-10 flex items-center justify-end group-hover:opacity-100",
      );
      archiveButton.setAttribute("aria-label", "チャットをアーカイブ");
      const leadingPinSlot = new FakeElement("div", { class: "flex w-4 shrink-0 items-center justify-center" });
      const leadingPin = new FakeElement("button", { "aria-label": "チャットを固定" });
      leadingPinSlot.appendChild(leadingPin);
      thread.insertBefore(leadingPinSlot, thread.children[0]);
    },
  });
  assert.ok(trailingRuntime.thread.querySelector("[data-codey-session-export]"));
  assert.ok(trailingRuntime.thread.querySelector("[data-codey-session-delete]"));
  assert.deepEqual(trailingRuntime.actionBar.children, [
    trailingRuntime.thread.querySelector("[data-codey-session-export]"),
    trailingRuntime.archiveButton,
    trailingRuntime.thread.querySelector("[data-codey-session-delete]"),
  ]);

  // Row with ONLY a Pin button, Confirm button, or dropdown menu trigger must NOT inject export/delete.
  for (const setupNonArchive of [
    ({ actionBar, archiveButton }) => {
      archiveButton.remove();
      const pinOnly = new FakeElement("button", { "aria-label": "チャットを固定" });
      pinOnly.__reactFiber$test = {
        memoizedProps: {},
        return: { memoizedProps: { isPinned: true, onPin: () => {}, onUnpin: () => {} }, return: null },
      };
      actionBar.appendChild(pinOnly);
    },
    ({ actionBar, archiveButton }) => {
      actionBar.setAttribute("class", "actionSlot-abc123 absolute end-0 top-0 flex justify-end group-hover:opacity-100");
      archiveButton.setAttribute("aria-label", "確認");
      archiveButton.textContent = "確認";
    },
    ({ actionBar, archiveButton }) => {
      actionBar.setAttribute("class", "actionSlot-abc123 absolute end-0 top-0 flex justify-end group-hover:opacity-100");
      archiveButton.setAttribute("aria-label", "オプション");
      archiveButton.setAttribute("aria-haspopup", "menu");
    },
  ]) {
    const runtime = loadInjection({ beforeRun: setupNonArchive });
    assert.equal(runtime.thread.querySelector("[data-codey-session-export]"), null);
    assert.equal(runtime.thread.querySelector("[data-codey-session-delete]"), null);
  }
});

test("findArchiveControl handles real Codex 364303 eV -> 134057 M.q Fiber trees across all pin/menu/retainArchive combinations", () => {
  // Helper mirroring Codex 364303 `eV` -> 134057 `M.q` -> Tooltip (with key=action.id) -> Button -> <button>.
  const attachEvButtonFiber = (button, { key = null, tooltipWraps = 2, mqFiber, ekProps = null }) => {
    let parent = mqFiber;
    if (ekProps) {
      parent = { memoizedProps: ekProps, return: mqFiber };
    } else if (key) {
      parent = { key, memoizedProps: { content: button.getAttribute("aria-label") }, return: mqFiber };
      for (let i = 1; i < tooltipWraps; i += 1) {
        parent = { memoizedProps: { asChild: true }, return: parent };
      }
    }
    button.__reactFiber$test = {
      memoizedProps: { "aria-label": button.getAttribute("aria-label") },
      return: {
        memoizedProps: { size: "3xs", uniform: true },
        return: parent,
      },
    };
  };

  // (a) pinAction + archive (trailingAction: null) in BOTH EN and Japanese (and with archiveAriaLabel omitted like eH):
  //     must pick thread-primary-action and NEVER mount beside thread-pin-action.
  for (const scenario of [
    { pinLabel: "Pin chat", archiveLabel: "Archive chat", archiveAriaLabel: "Archive chat", withKeys: true },
    { pinLabel: "チャットを固定", archiveLabel: "チャットをアーカイブ", archiveAriaLabel: "チャットをアーカイブ", withKeys: true },
    { pinLabel: "チャットを固定", archiveLabel: "チャットをアーカイブ", archiveAriaLabel: undefined, withKeys: true },
    { pinLabel: "チャットを固定", archiveLabel: "チャットをアーカイブ", archiveAriaLabel: "チャットをアーカイブ", withKeys: false },
  ]) {
    const runtime = loadInjection({
      withPinButton: true,
      beforeRun({ archiveButton, pinButton, thread }) {
        pinButton.setAttribute("aria-label", scenario.pinLabel);
        archiveButton.setAttribute("aria-label", scenario.archiveLabel);
        const evFiber = {
          memoizedProps: {
            archive: () => {},
            archiveAriaLabel: scenario.archiveAriaLabel,
            getMenuItems: undefined,
            pinAction: { ariaLabel: scenario.pinLabel, isPinned: false, save: async () => {} },
            primaryAction: undefined,
            retainArchiveAction: false,
          },
          return: { memoizedProps: {}, return: null, stateNode: thread },
        };
        const mqFiber = {
          memoizedProps: {
            actions: [
              { id: "thread-pin-action", ariaLabel: scenario.pinLabel, onClick: () => {} },
              { id: "thread-primary-action", ariaLabel: scenario.archiveLabel, onClick: () => {} },
            ],
            leadingAction: null,
            trailingAction: null,
          },
          return: evFiber,
        };
        attachEvButtonFiber(pinButton, {
          key: scenario.withKeys ? "thread-pin-action" : null,
          mqFiber,
        });
        attachEvButtonFiber(archiveButton, {
          key: scenario.withKeys ? "thread-primary-action" : null,
          tooltipWraps: 4,
          mqFiber,
        });
      },
    });
    const exportButton = runtime.thread.querySelector("[data-codey-session-export]");
    const deleteButton = runtime.thread.querySelector("[data-codey-session-delete]");
    assert.ok(exportButton, `expected export button in eV combo (a) (${scenario.archiveLabel})`);
    assert.ok(deleteButton, `expected delete button in eV combo (a) (${scenario.archiveLabel})`);
    assert.deepEqual(runtime.actionBar.children, [
      runtime.pinButton,
      exportButton,
      runtime.archiveButton,
      deleteButton,
    ]);
  }

  // (b) pinAction + getMenuItems + retainArchiveAction: true (non-null trailingAction containing MoreActionsButton)
  //     in EN and Japanese -> must pick thread-primary-action, never Pin or MoreActions.
  for (const scenario of [
    { pinLabel: "Pin chat", archiveLabel: "Archive chat", moreLabel: "More actions" },
    { pinLabel: "チャットを固定", archiveLabel: "チャットをアーカイブ", moreLabel: "その他の操作" },
  ]) {
    let moreButton;
    const runtime = loadInjection({
      withPinButton: true,
      beforeRun({ actionBar, archiveButton, pinButton, thread }) {
        pinButton.setAttribute("aria-label", scenario.pinLabel);
        archiveButton.setAttribute("aria-label", scenario.archiveLabel);
        moreButton = new FakeElement("button", {
          "aria-haspopup": "menu",
          "aria-label": scenario.moreLabel,
        });
        actionBar.appendChild(moreButton);
        const evFiber = {
          memoizedProps: {
            archive: () => {},
            archiveAriaLabel: scenario.archiveLabel,
            getMenuItems: () => [],
            pinAction: { ariaLabel: scenario.pinLabel, isPinned: false, save: async () => {} },
            primaryAction: undefined,
            retainArchiveAction: true,
          },
          return: { memoizedProps: {}, return: null, stateNode: thread },
        };
        const mqFiber = {
          memoizedProps: {
            actions: [
              { id: "thread-pin-action", ariaLabel: scenario.pinLabel, onClick: () => {} },
              { id: "thread-primary-action", ariaLabel: scenario.archiveLabel, onClick: () => {} },
            ],
            leadingAction: null,
            trailingAction: { type: "Fragment", props: { children: [{}, null] } },
          },
          return: evFiber,
        };
        attachEvButtonFiber(pinButton, { key: "thread-pin-action", mqFiber });
        attachEvButtonFiber(archiveButton, { key: "thread-primary-action", tooltipWraps: 3, mqFiber });
        attachEvButtonFiber(moreButton, {
          mqFiber,
          ekProps: { ariaLabel: scenario.moreLabel, getItems: () => [], onBeforeOpen: () => {} },
        });
      },
    });
    const exportButton = runtime.thread.querySelector("[data-codey-session-export]");
    const deleteButton = runtime.thread.querySelector("[data-codey-session-delete]");
    assert.ok(exportButton, `expected export button in eV combo (b) (${scenario.archiveLabel})`);
    assert.ok(deleteButton, `expected delete button in eV combo (b) (${scenario.archiveLabel})`);
    assert.deepEqual(runtime.actionBar.children, [
      runtime.pinButton,
      exportButton,
      runtime.archiveButton,
      deleteButton,
      moreButton,
    ]);
  }

  // (c) pinAction + getMenuItems + retainArchiveAction: false (`actions: [thread-pin-action]`,
  //     archiveAriaLabel still set on eV, trailingAction = MoreActionsButton) -> must return undefined
  //     and NEVER mount export/delete beside Pin or MoreActions (even without aria-haspopup on MoreActions).
  for (const withAriaHasPopup of [true, false]) {
    const runtime = loadInjection({
      withPinButton: true,
      beforeRun({ actionBar, archiveButton, pinButton, thread }) {
        archiveButton.remove();
        pinButton.setAttribute("aria-label", "チャットを固定");
        const moreButton = new FakeElement("button", {
          "aria-label": "その他の操作",
          ...(withAriaHasPopup ? { "aria-haspopup": "menu" } : {}),
        });
        actionBar.appendChild(moreButton);
        const evFiber = {
          memoizedProps: {
            archive: () => {},
            archiveAriaLabel: "Archive chat",
            getMenuItems: () => [],
            pinAction: { ariaLabel: "チャットを固定", isPinned: false, save: async () => {} },
            primaryAction: undefined,
            retainArchiveAction: false,
          },
          return: { memoizedProps: {}, return: null, stateNode: thread },
        };
        const mqFiber = {
          memoizedProps: {
            actions: [
              { id: "thread-pin-action", ariaLabel: "チャットを固定", onClick: () => {} },
            ],
            leadingAction: null,
            trailingAction: { type: "ek" },
          },
          return: evFiber,
        };
        attachEvButtonFiber(pinButton, { key: "thread-pin-action", mqFiber });
        attachEvButtonFiber(moreButton, { mqFiber });
      },
    });
    assert.equal(runtime.thread.querySelector("[data-codey-session-export]"), null);
    assert.equal(runtime.thread.querySelector("[data-codey-session-delete]"), null);
  }
});

test("installTasksImportButton works in zh-TW/zh-HK, zh-CN, and arbitrary locales via aria-haspopup='menu' and React Fiber IDs", () => {
  // 1. zh-TW/zh-HK and zh-CN localized labels & headings.
  for (const scenario of [
    { heading: "Tasks", localizedHeading: "對話", optionsLabel: "對話側邊欄選項", newLabel: "新對話" },
    { heading: "Recents", localizedHeading: "聊天", optionsLabel: "聊天侧边栏选项", newLabel: "新聊天" },
    { heading: "Chats", localizedHeading: "Chats", optionsLabel: "Chat sidebar options", newLabel: "New chat" },
  ]) {
    const runtime = loadInjection({
      beforeRun({ newTaskButton, tasksOptionsButton, tasksSection, tasksToggle }) {
        tasksSection.setAttribute("data-app-action-sidebar-section-heading", scenario.heading);
        tasksToggle.textContent = scenario.localizedHeading;
        tasksOptionsButton.setAttribute("aria-label", scenario.optionsLabel);
        tasksOptionsButton.setAttribute("class", "native-options-only");
        newTaskButton.setAttribute("aria-label", scenario.newLabel);
        newTaskButton.setAttribute("class", "native-new-chat-pill");
      },
    });
    const importButton = runtime.tasksSection.querySelector("[data-codey-tasks-import]");
    assert.ok(importButton, `expected tasks import button for ${scenario.optionsLabel}`);
    assert.equal(importButton.getAttribute("class"), "native-new-chat-pill");
    assert.deepEqual(runtime.tasksActionBar.children, [
      importButton,
      runtime.tasksOptionsButton,
      runtime.newTaskButton,
    ]);
  }

  // 2. Arbitrary locale (Japanese) via aria-haspopup="menu" + sibling non-menu action button.
  const menuAttrRuntime = loadInjection({
    beforeRun({ newTaskButton, tasksOptionsButton, tasksSection, tasksToggle }) {
      tasksSection.setAttribute("data-app-action-sidebar-section-heading", "Tasks");
      tasksToggle.textContent = "チャット";
      tasksOptionsButton.setAttribute("aria-label", "チャットサイドバーオプション");
      tasksOptionsButton.setAttribute("aria-haspopup", "menu");
      tasksOptionsButton.setAttribute("class", "native-options-only");
      newTaskButton.setAttribute("aria-label", "新しいチャット");
      newTaskButton.setAttribute("class", "native-ja-new-chat-pill");
    },
  });
  const jaImportButton = menuAttrRuntime.tasksSection.querySelector("[data-codey-tasks-import]");
  assert.ok(jaImportButton);
  assert.equal(jaImportButton.getAttribute("class"), "native-ja-new-chat-pill");
  assert.deepEqual(menuAttrRuntime.tasksActionBar.children, [
    jaImportButton,
    menuAttrRuntime.tasksOptionsButton,
    menuAttrRuntime.newTaskButton,
  ]);

  // 3. Arbitrary locale (German) via React Fiber IDs without aria-haspopup="menu".
  const fiberTasksRuntime = loadInjection({
    beforeRun({ newTaskButton, tasksOptionsButton, tasksSection, tasksToggle }) {
      tasksSection.setAttribute("data-app-action-sidebar-section-heading", "Recents");
      tasksToggle.textContent = "Chats";
      tasksOptionsButton.setAttribute("aria-label", "Chat-Seitenleistenoptionen");
      tasksOptionsButton.setAttribute("class", "native-options-only");
      tasksOptionsButton.__reactFiber$test = {
        memoizedProps: {},
        return: {
          memoizedProps: { id: "sidebarElectron.flatProjectSidebar.chatOptionsLabel" },
          return: null,
        },
      };
      newTaskButton.setAttribute("aria-label", "Neuer Chat");
      newTaskButton.setAttribute("class", "native-de-new-chat-pill");
      newTaskButton.__reactFiber$test = {
        memoizedProps: {
          children: { props: { id: "sidebarElectron.newThread" } },
        },
        return: null,
      };
    },
  });
  const deImportButton = fiberTasksRuntime.tasksSection.querySelector("[data-codey-tasks-import]");
  assert.ok(deImportButton);
  assert.equal(deImportButton.getAttribute("class"), "native-de-new-chat-pill");
  assert.deepEqual(fiberTasksRuntime.tasksActionBar.children, [
    deImportButton,
    fiberTasksRuntime.tasksOptionsButton,
    fiberTasksRuntime.newTaskButton,
  ]);
});

test("dictation Enter shortcut preserves zh-HK/zh-TW/zh-CN Stop button and works in arbitrary locales via [data-dictation-recording-controls] and React Fiber IDs", () => {
  // 1. zh-HK ("停止口述" + "結束聽寫並提交") and zh-TW ("停止聽寫" + "轉錄並傳送").
  for (const [stopLabel, submitLabel] of [
    ["停止口述", "結束聽寫並提交"],
    ["停止聽寫", "轉錄並傳送"],
    ["停止听写", "转录并发送"],
  ]) {
    const runtime = loadInjection();
    const bar = runtime.document.body.appendChild(new FakeElement("div", {
      "data-dictation-recording-controls": "",
    }));
    const cancelButton = bar.appendChild(new FakeElement("button", { "aria-label": "取消聽寫" }));
    const stopButton = bar.appendChild(new FakeElement("button", { "aria-label": stopLabel }));
    const submitButton = bar.appendChild(new FakeElement("button", { "aria-label": submitLabel }));
    let submitClicks = 0;
    submitButton.addEventListener("click", () => { submitClicks += 1; });

    // Enter on Stop dictation button must keep native stop-and-insert behavior.
    runtime.document.activeElement = stopButton;
    const stopEnter = runtime.dispatchWindowEvent("keydown", { key: "Enter", keyCode: 13, target: stopButton });
    assert.equal(stopEnter.defaultPrevented, false, `Enter on "${stopLabel}" should not be hijacked`);
    assert.equal(submitClicks, 0);

    // Enter on Cancel button triggers Transcribe and send.
    runtime.document.activeElement = cancelButton;
    const cancelEnter = runtime.dispatchWindowEvent("keydown", { key: "Enter", keyCode: 13, target: cancelButton });
    assert.equal(cancelEnter.defaultPrevented, true);
    assert.equal(submitClicks, 1);
  }

  // 2. Arbitrary locale (German) via React Fiber IDs (`composer.dictation.submit.aria` / `composer.dictation.cancel.aria`).
  const deRuntime = loadInjection();
  const deBar = deRuntime.document.body.appendChild(new FakeElement("div", {
    "data-dictation-recording-controls": "",
  }));
  const deCancel = deBar.appendChild(new FakeElement("button", { "aria-label": "Diktat abbrechen" }));
  const deStop = deBar.appendChild(new FakeElement("button", { "aria-label": "Diktat beenden" }));
  deStop.__reactFiber$test = {
    memoizedProps: {},
    return: { memoizedProps: { content: { props: { id: "composer.dictation.cancel.aria" } } }, return: null },
  };
  const deSubmit = deBar.appendChild(new FakeElement("button", { "aria-label": "Transkribieren und senden" }));
  deSubmit.__reactFiber$test = {
    memoizedProps: {},
    return: { memoizedProps: { content: { props: { id: "composer.dictation.submit.aria" } } }, return: null },
  };
  let deSubmitClicks = 0;
  deSubmit.addEventListener("click", () => { deSubmitClicks += 1; });

  deRuntime.document.activeElement = deStop;
  const deStopEnter = deRuntime.dispatchWindowEvent("keydown", { key: "Enter", keyCode: 13, target: deStop });
  assert.equal(deStopEnter.defaultPrevented, false);
  assert.equal(deSubmitClicks, 0);

  deRuntime.document.activeElement = deCancel;
  const deCancelEnter = deRuntime.dispatchWindowEvent("keydown", { key: "Enter", keyCode: 13, target: deCancel });
  assert.equal(deCancelEnter.defaultPrevented, true);
  assert.equal(deSubmitClicks, 1);

  // 3. Arbitrary locale (Japanese) scoped by [data-dictation-recording-controls] + [data-dictation-button="dictating"] without Fiber.
  const jaRuntime = loadInjection();
  const jaBar = jaRuntime.document.body.appendChild(new FakeElement("div", {
    "data-dictation-recording-controls": "",
  }));
  const jaCancel = jaBar.appendChild(new FakeElement("button", { "aria-label": "音声入力をキャンセル" }));
  const jaWaveform = jaBar.appendChild(new FakeElement("button", {
    "aria-label": "ライブ文字起こしを表示",
    "aria-pressed": "false",
  }));
  jaWaveform.appendChild(new FakeElement("canvas"));
  const jaStop = jaBar.appendChild(new FakeElement("button", {
    "aria-label": "音声入力を停止",
    "data-dictation-button": "dictating",
  }));
  const jaSubmit = jaBar.appendChild(new FakeElement("button", { "aria-label": "文字起こしして送信" }));
  let jaSubmitClicks = 0;
  jaSubmit.addEventListener("click", () => { jaSubmitClicks += 1; });

  jaRuntime.document.activeElement = jaStop;
  const jaStopEnter = jaRuntime.dispatchWindowEvent("keydown", { key: "Enter", keyCode: 13, target: jaStop });
  assert.equal(jaStopEnter.defaultPrevented, false);
  assert.equal(jaSubmitClicks, 0);

  jaRuntime.document.activeElement = jaCancel;
  const jaCancelEnter = jaRuntime.dispatchWindowEvent("keydown", { key: "Enter", keyCode: 13, target: jaCancel });
  assert.equal(jaCancelEnter.defaultPrevented, true);
  assert.equal(jaSubmitClicks, 1);

  // 4. [data-dictation-recording-controls] without a submit button after Stop must NOT hijack Enter.
  jaSubmit.remove();
  const noSubmitEnter = jaRuntime.dispatchWindowEvent("keydown", { key: "Enter", keyCode: 13, target: jaCancel });
  assert.equal(noSubmitEnter.defaultPrevented, false);
  assert.equal(jaSubmitClicks, 1);
});
