import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

import { FakeElementCore } from "./helpers/fake-element.mjs";

const source = readFileSync(new URL("../public/renderer-inject.js", import.meta.url), "utf8");
const bridgeSource = readFileSync(new URL("../public/codey-bridge.js", import.meta.url), "utf8");

class FakeElement extends FakeElementCore {}

const createRuntime = ({ styleSheets = [] } = {}) => {
  const timers = new Map();
  let nextTimer = 0;
  const subscribers = [];
  const mutationObservers = [];
  const body = new FakeElement("body", { connected: true });
  const documentElement = body.appendChild(new FakeElement("html"));
  const document = {
    body,
    styleSheets,
    visibilityState: "visible",
    documentElement,
    querySelector() {
      return null;
    },
    querySelectorAll(selector) {
      if (selector === "header") return [];
      if (selector === "nav") return [];
      return documentElement.querySelectorAll(selector);
    },
    createElement(tagName) {
      return new FakeElement(tagName);
    },
    getElementById(id) {
      return documentElement.querySelector(`#${id}`) || body.querySelector(`#${id}`);
    },
  };
  const windowListeners = new Map();
  const window = {
    __codeyNativeModelSelectionOnly: false,
    __codeySessionToolsInjectLoaded: true,
    addEventListener(name, listener) { windowListeners.set(name, listener); },
    clearTimeout(id) {
      timers.delete(id);
    },
    dispatchEvent() {},
    getComputedStyle() {
      return { display: "flex", visibility: "visible" };
    },
    localStorage: {
      getItem() { return null; },
      key() { return null; },
      length: 0,
      setItem() {},
    },
    setTimeout(callback, delay) {
      nextTimer += 1;
      timers.set(nextTimer, { callback, delay });
      return nextTimer;
    },
  };
  window.window = window;
  const context = vm.createContext({
    console,
    document,
    HTMLElement: FakeElement,
    location: { pathname: "/", search: "" },
    MutationObserver: class {
      constructor(handler) {
        this.handler = handler;
        this.options = null;
        this.target = null;
        mutationObservers.push(this);
      }
      disconnect() {}
      observe(target, options) {
        this.target = target;
        this.options = options;
      }
    },
    URLSearchParams,
    window,
  });
  const disposeSymbol = vm.runInContext("Symbol.dispose", context);
  vm.runInContext(bridgeSource, context);
  window.__codeyMutationDispatcher = {
    snapshot: () => ({ observerInstalled: true }),
    subscribe(handler, options) {
      const entry = { handler, options, disconnected: false };
      subscribers.push(entry);
      return () => {
        entry.disconnected = true;
      };
    },
  };
  vm.runInContext(source, context);
  timers.clear();
  const bootstrap = subscribers.find(({ options }) => options.attributes === true);
  assert.ok(bootstrap, "renderer bootstrap should subscribe to shared mutations");
  assert.ok(
    bootstrap.options.attributeFilter.includes("data-state"),
    "renderer bootstrap should include data-state in attributeFilter",
  );
  return { body, bootstrap, disposeSymbol, document, documentElement, subscribers, timers, window, windowListeners };
};

const attributeMutation = (target, attributeName) => ({
  attributeName,
  target,
  type: "attributes",
  addedNodes: [],
  removedNodes: [],
});

const childListMutation = (target, addedNodes = [], removedNodes = []) => ({
  target,
  type: "childList",
  addedNodes,
  removedNodes,
});

test("streaming childList changes inside a mounted turn skip selector scans", () => {
  const runtime = createRuntime();
  const turn = runtime.body.appendChild(new FakeElement("div", {
    attributes: { "data-turn-key": "turn-1" },
  }));
  const content = turn.appendChild(new FakeElement("div"));
  const added = new FakeElement("span");
  let scans = 0;
  const scan = (selector) => {
    scans += 1;
    return null;
  };
  content.querySelector = scan;
  added.querySelector = scan;
  added.matches = (selector) => {
    scans += 1;
    return false;
  };

  runtime.bootstrap.handler([childListMutation(content, [added])]);

  assert.equal(scans, 0);
  assert.equal(runtime.timers.size, 0);
});

test("turn-external sidebar and navigation root changes still schedule probes", () => {
  const runtime = createRuntime();
  const sidebarRoot = runtime.body.appendChild(new FakeElement("div"));
  const sidebarMarker = new FakeElement("div", {
    attributes: { "data-app-action-sidebar-scroll": "" },
  });
  sidebarRoot.querySelector = (selector) => (
    selector.includes("data-app-action-sidebar-scroll") ? sidebarMarker : null
  );
  runtime.bootstrap.handler([childListMutation(sidebarRoot, [sidebarMarker])]);
  assert.equal(runtime.timers.size, 1);
  assert.ok([...runtime.timers.values()].some(({ delay }) => delay === 60));

  runtime.timers.clear();
  const navRoot = runtime.body.appendChild(new FakeElement("div", {
    attributes: { "data-sidebar-navigation-root": "" },
  }));
  const navChild = navRoot.appendChild(new FakeElement("div"));
  runtime.bootstrap.handler([childListMutation(runtime.body, [navRoot])]);
  assert.equal(runtime.timers.size, 1);
  assert.ok(navChild);
});

test("turn-external attribute changes still process sidebar navigation root and sidebar updates", () => {
  const runtime = createRuntime();
  const navRoot = runtime.body.appendChild(new FakeElement("div", {
    attributes: { "data-sidebar-navigation-root": "" },
  }));
  runtime.bootstrap.handler([attributeMutation(navRoot)]);
  assert.equal(runtime.timers.size, 1);

  runtime.timers.clear();
  const sidebar = runtime.body.appendChild(new FakeElement("nav", {
    attributes: { "data-app-action-sidebar-scroll": "" },
  }));
  runtime.bootstrap.handler([attributeMutation(sidebar)]);
  assert.equal(runtime.timers.size, 1);
});

test("turn-external prompt-like wrappers still run the bootstrap probe", () => {
  const runtime = createRuntime();
  const wrapper = runtime.body.appendChild(new FakeElement("section"));
  const prompt = new FakeElement("div", {
    attributes: { "data-app-action-sidebar-thread-id": "thread-1" },
  });
  wrapper.querySelector = (selector) => (
    selector.includes("data-app-action-sidebar-thread-id") ? prompt : null
  );

  runtime.bootstrap.handler([childListMutation(runtime.body, [wrapper])]);

  assert.equal(prompt.getAttribute("data-app-action-sidebar-thread-id"), "thread-1");
  assert.equal(runtime.timers.size, 1);
});

test("hover data-state transitions stay no-ops while open menus sync data-codey-open-within", () => {
  const runtime = createRuntime();
  const rowGroup = runtime.documentElement.appendChild(new FakeElement("div", {
    attributes: { class: "group group/project-source" },
  }));
  const buttonContainer = rowGroup.appendChild(new FakeElement("div", {
    attributes: { class: "has-[button[data-state=open]]:opacity-100" },
  }));
  const tooltipTrigger = rowGroup.appendChild(new FakeElement("span", {
    attributes: { "data-state": "closed" },
  }));
  const menuButton = buttonContainer.appendChild(new FakeElement("button", {
    attributes: { "data-state": "closed" },
  }));

  tooltipTrigger.setAttribute("data-state", "delayed-open");
  runtime.bootstrap.handler([attributeMutation(tooltipTrigger, "data-state")]);
  assert.equal(rowGroup.hasAttribute("data-codey-open-within"), false);
  assert.equal(buttonContainer.hasAttribute("data-codey-open-within"), false);
  assert.equal(runtime.timers.size, 0);

  tooltipTrigger.setAttribute("data-state", "closed");
  runtime.bootstrap.handler([attributeMutation(tooltipTrigger, "data-state")]);
  assert.equal(rowGroup.hasAttribute("data-codey-open-within"), false);
  assert.equal(runtime.timers.size, 0);

  menuButton.setAttribute("data-state", "open");
  runtime.bootstrap.handler([attributeMutation(menuButton, "data-state")]);
  assert.equal(rowGroup.getAttribute("data-codey-open-within"), "");
  assert.equal(buttonContainer.getAttribute("data-codey-open-within"), "");

  menuButton.setAttribute("data-state", "closed");
  runtime.bootstrap.handler([attributeMutation(menuButton, "data-state")]);
  assert.equal(rowGroup.hasAttribute("data-codey-open-within"), false);
  assert.equal(buttonContainer.hasAttribute("data-codey-open-within"), false);

  const insertedWrapper = new FakeElement("div");
  const nestedButtonHost = insertedWrapper.appendChild(new FakeElement("div", {
    attributes: { class: "has-[button[data-state=open]]:opacity-100" },
  }));
  const nestedOpenButton = nestedButtonHost.appendChild(new FakeElement("button", {
    attributes: { "data-state": "open" },
  }));
  rowGroup.appendChild(insertedWrapper);
  runtime.bootstrap.handler([childListMutation(rowGroup, [insertedWrapper], [])]);
  assert.equal(rowGroup.getAttribute("data-codey-open-within"), "");
  assert.equal(nestedButtonHost.getAttribute("data-codey-open-within"), "");
  assert.equal(nestedOpenButton.getAttribute("data-state"), "open");

  insertedWrapper.remove();
  runtime.bootstrap.handler([childListMutation(rowGroup, [], [insertedWrapper])]);
  assert.equal(rowGroup.hasAttribute("data-codey-open-within"), false);
  assert.equal(nestedButtonHost.hasAttribute("data-codey-open-within"), false);
});

test("runtime stylesheet fallback rewrites unpatched link stylesheets and skips pre-patched ones", () => {
  const head = new FakeElement("head", { connected: true });
  const unpatchedLink = head.appendChild(new FakeElement("link", {
    attributes: {
      rel: "stylesheet",
      href: "app://-/assets/async/e77f816560c6.css",
    },
  }));
  const prePatchedLink = head.appendChild(new FakeElement("link", {
    attributes: {
      rel: "stylesheet",
      href: "app://-/assets/async/166572aa20c2.css",
    },
  }));
  const unpatchedSheet = {
    ownerNode: unpatchedLink,
    disabled: false,
    cssRules: [
      {
        selectorText: ".group-has-\\[\\[data-state\\=open\\]\\]\\:opacity-100:is(:where(.group):has([data-state=\"open\"]) *)",
        cssText: ".group-has-\\[\\[data-state\\=open\\]\\]\\:opacity-100:is(:where(.group):has([data-state=\"open\"]) *) { opacity: 1; }",
      },
      {
        selectorText: ".has-\\[button\\[data-state\\=open\\]\\]\\:opacity-100:has(:is(button[data-state=\"open\"]))",
        cssText: ".has-\\[button\\[data-state\\=open\\]\\]\\:opacity-100:has(:is(button[data-state=\"open\"])) { opacity: 1; }",
      },
    ],
  };
  const prePatchedSheet = {
    ownerNode: prePatchedLink,
    disabled: false,
    cssRules: [
      {
        selectorText: ":where(.card-abc123)[data-codey-open-within]",
        cssText: ":where(.card-abc123)[data-codey-open-within] { opacity: 1 !important; }",
      },
      {
        selectorText: ":root",
        cssText: ":root { --codey-css-open-state-has-patched: 1; }",
      },
    ],
  };

  createRuntime({ styleSheets: [unpatchedSheet, prePatchedSheet] });

  assert.equal(unpatchedSheet.disabled, true);
  assert.equal(unpatchedLink.parentElement, null);
  assert.equal(prePatchedSheet.disabled, false);
  assert.equal(prePatchedLink.getAttribute("data-codey-open-state-patched"), "true");
  const replacementStyle = head.children.find((child) => child.tagName === "STYLE");
  assert.ok(replacementStyle, "unpatched <link> should be replaced with a <style>");
  assert.equal(replacementStyle.getAttribute("data-href"), "app://-/assets/async/e77f816560c6.css");
  assert.doesNotMatch(replacementStyle.textContent, /:has\([^)]*data-state/);
  assert.match(replacementStyle.textContent, /:where\(\.group\)\[data-codey-open-within\]/);
  assert.match(
    replacementStyle.textContent,
    /\.has-\\\[button\\\[data-state\\=open\\\]\\\]\\:opacity-100\[data-codey-open-within\]/,
  );
});

test("open-within sync remains active after session tools disconnect bootstrap and adapts to renamed bundle classes", async () => {
  const prePatchedLink = new FakeElement("link", {
    attributes: {
      rel: "stylesheet",
      href: "app://-/assets/async/future-bundle-99aabbcc.css",
    },
  });
  const prePatchedSheet = {
    ownerNode: prePatchedLink,
    disabled: false,
    cssRules: [
      {
        selectorText: ":where(.threadCard-Zx98Ab)[data-codey-open-within], :where(.threadCard-Zx98Ab > *)[data-codey-open-within]",
        cssText: ":where(.threadCard-Zx98Ab)[data-codey-open-within], :where(.threadCard-Zx98Ab > *)[data-codey-open-within] { content-visibility: visible; }",
      },
      {
        selectorText: ":root",
        cssText: ":root { --codey-css-open-state-has-patched: 1; }",
      },
    ],
  };
  const runtime = createRuntime({ styleSheets: [prePatchedSheet] });
  await runtime.window.__codeyLoadSessionTools();

  assert.equal(runtime.bootstrap.disconnected, true, "bootstrap observer should disconnect once session tools load");
  const openStateSubscriber = runtime.subscribers.find(
    (entry) => entry !== runtime.bootstrap && !entry.disconnected && entry.options.attributeFilter?.includes("data-state"),
  );
  assert.ok(openStateSubscriber, "dedicated open-state observer should stay subscribed after bootstrap disconnects");

  const customCard = runtime.documentElement.appendChild(new FakeElement("div", {
    attributes: { class: "threadCard-Zx98Ab group/future-sidebar" },
  }));
  const cardChild = customCard.appendChild(new FakeElement("div", {
    attributes: { class: "has-[[data-state=open]]:bg-primary-ghost-hover" },
  }));
  const buttonHost = cardChild.appendChild(new FakeElement("div", {
    attributes: { class: "has-[button[data-state=open]]:bg-primary-ghost-hover" },
  }));
  const menuButton = buttonHost.appendChild(new FakeElement("button", {
    attributes: { "data-state": "closed" },
  }));

  menuButton.setAttribute("data-state", "open");
  openStateSubscriber.handler([attributeMutation(menuButton, "data-state")]);

  assert.equal(customCard.getAttribute("data-codey-open-within"), "");
  assert.equal(cardChild.getAttribute("data-codey-open-within"), "");
  assert.equal(buttonHost.getAttribute("data-codey-open-within"), "");

  menuButton.setAttribute("data-state", "closed");
  openStateSubscriber.handler([attributeMutation(menuButton, "data-state")]);

  assert.equal(customCard.hasAttribute("data-codey-open-within"), false);
  assert.equal(cardChild.hasAttribute("data-codey-open-within"), false);
  assert.equal(buttonHost.hasAttribute("data-codey-open-within"), false);
});

test("harvests pre-patched open-within classes from :root metadata without walking earlier cssRules", () => {
  const prePatchedLink = new FakeElement("link", {
    attributes: {
      rel: "stylesheet",
      href: "app://-/assets/async/meta-patched-11223344.css",
    },
  });
  const encodedMeta = encodeURIComponent(JSON.stringify({
    a: ["customMetaGroup", "has-meta-any"],
    b: ["has-meta-button"],
  }));
  let earlierRuleReads = 0;
  const untouchedRule = {
    get selectorText() {
      earlierRuleReads += 1;
      return ".unused";
    },
    get cssText() {
      earlierRuleReads += 1;
      return ".unused { color: red; }";
    },
  };
  const prePatchedSheet = {
    ownerNode: prePatchedLink,
    disabled: false,
    cssRules: [
      untouchedRule,
      untouchedRule,
      {
        selectorText: ":root",
        cssText: `:root { --codey-css-open-state-has-patched: 1; --codey-open-within-classes: "${encodedMeta}"; }`,
      },
    ],
  };
  const runtime = createRuntime({ styleSheets: [prePatchedSheet] });
  assert.equal(earlierRuleReads, 0, "O(1) :root metadata must avoid scanning earlier CSS rules");

  const card = runtime.documentElement.appendChild(new FakeElement("div", {
    attributes: { class: "customMetaGroup" },
  }));
  const anyHost = card.appendChild(new FakeElement("div", {
    attributes: { class: "has-meta-any" },
  }));
  const btnHost = anyHost.appendChild(new FakeElement("div", {
    attributes: { class: "has-meta-button" },
  }));
  const trigger = btnHost.appendChild(new FakeElement("button", {
    attributes: { "data-state": "open" },
  }));
  runtime.bootstrap.handler([attributeMutation(trigger, "data-state")]);
  assert.equal(card.getAttribute("data-codey-open-within"), "");
  assert.equal(anyHost.getAttribute("data-codey-open-within"), "");
  assert.equal(btnHost.getAttribute("data-codey-open-within"), "");
});

test("rewrites modal :has([aria-modal=true]:not([data-state=closed])) CSS and syncs data-codey-active-modal", () => {
  const head = new FakeElement("head");
  const modalLink = head.appendChild(new FakeElement("link", {
    attributes: {
      rel: "stylesheet",
      href: "app://-/assets/async/edfeaecba0db.css",
    },
  }));
  const modalSheet = {
    ownerNode: modalLink,
    disabled: false,
    cssRules: [
      {
        selectorText: "body:has(dialog:modal,[aria-modal=true]:not([data-state=closed])) .reopen-H8WhBg:popover-open",
        cssText: "body:has(dialog:modal,[aria-modal=true]:not([data-state=closed])) .reopen-H8WhBg:popover-open { display: none; }",
      },
    ],
  };
  const runtime = createRuntime({ styleSheets: [modalSheet] });
  const replacementStyle = head.children.find(
    (child) => child.tagName === "STYLE" && child.getAttribute("data-codey-open-state-patched") === "true",
  );
  assert.ok(replacementStyle);
  assert.match(replacementStyle.textContent, /body:has\(dialog:modal,\[data-codey-active-modal\]\)/);

  const modal = runtime.documentElement.appendChild(new FakeElement("div", {
    attributes: { "aria-modal": "true", "data-state": "open" },
  }));
  runtime.bootstrap.handler([{ type: "childList", target: runtime.documentElement, addedNodes: [modal], removedNodes: [] }]);
  assert.equal(modal.getAttribute("data-codey-active-modal"), "");

  modal.setAttribute("data-state", "closed");
  runtime.bootstrap.handler([attributeMutation(modal, "data-state")]);
  assert.equal(modal.hasAttribute("data-codey-active-modal"), false);

  modal.setAttribute("data-state", "open");
  runtime.bootstrap.handler([attributeMutation(modal, "data-state")]);
  assert.equal(modal.getAttribute("data-codey-active-modal"), "");

  modal.setAttribute("aria-modal", "false");
  runtime.bootstrap.handler([attributeMutation(modal, "aria-modal")]);
  assert.equal(modal.hasAttribute("data-codey-active-modal"), false);
});

const mountAccountUsageSidebar = (runtime) => {
  const sidebarRoot = runtime.documentElement.appendChild(new FakeElement("div"));
  const sidebarNav = sidebarRoot.appendChild(new FakeElement("nav"));
  const sidebarScroll = sidebarNav.appendChild(new FakeElement("div", {
    attributes: { "data-app-action-sidebar-scroll": "" },
  }));
  const footerHost = sidebarRoot.appendChild(new FakeElement("div"));
  const nativeProfileFooter = footerHost.appendChild(new FakeElement("div"));
  nativeProfileFooter.appendChild(new FakeElement("button"));
  return { sidebarRoot, sidebarNav, sidebarScroll, footerHost, nativeProfileFooter };
};

const formatExpectedFetchedTime = (timestampSeconds) => new Date(timestampSeconds * 1000)
  .toLocaleTimeString("zh-CN", {
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });

test("stale ok account usage preserves fetchedAt and surfaces stale message when AppServer fallback fails, then recovers", async () => {
  const runtime = createRuntime();
  mountAccountUsageSidebar(runtime);

  const staleFetchedAt = Math.floor(new Date(2026, 4, 10, 9, 7).getTime() / 1000);
  const freshFetchedAt = Math.floor(new Date(2026, 4, 10, 10, 23).getTime() / 1000);
  const resetsAt = Math.floor(Date.now() / 1000) + 3 * 24 * 3600;
  let appServerCalls = 0;
  let accountUsageResponse = {
    status: "ok",
    stale: true,
    planType: "plus",
    fetchedAt: staleFetchedAt,
    message: "额度刷新失败，正在使用本周上次成功获取的数据，统计截止时间保持不变。",
    primary: { usedPercent: 35, windowMinutes: 10080, resetsAt },
  };

  runtime.window.__codeyReadAccountRateLimits = async () => {
    appServerCalls += 1;
    throw new Error("AppServer rateLimits unavailable");
  };
  runtime.window.__codexSessionDeleteBridge = async (path) => {
    if (path === "/account/usage") return accountUsageResponse;
    return { status: "ok" };
  };

  await runtime.window.__codeyRefreshAccountUsage();

  const usage = runtime.document.getElementById("codey-account-usage");
  assert.ok(usage, "account usage widget should mount");
  assert.equal(appServerCalls, 1, "stale backend snapshot should attempt AppServer fallback first");
  assert.equal(usage.dataset.codeyState, "stale");
  assert.equal(
    usage.title,
    "额度刷新失败，正在使用本周上次成功获取的数据，统计截止时间保持不变。",
  );
  assert.equal(
    usage.getAttribute("title"),
    "额度刷新失败，正在使用本周上次成功获取的数据，统计截止时间保持不变。",
  );
  assert.match(usage.getAttribute("aria-label"), /周额度剩余 65%/);
  assert.match(usage.getAttribute("aria-label"), /；刷新失败，显示上次结果$/);
  assert.ok(
    usage.innerHTML.includes(
      `<span class="codey-usage-details-updated">更新于 ${formatExpectedFetchedTime(staleFetchedAt)}</span>`,
    ),
    "fetchedAt label should be preserved in tooltip heading",
  );
  assert.match(
    usage.innerHTML,
    /<div id="codey-account-usage-details"[\s\S]*?<div class="codey-usage-details-notice" data-tone="warning">额度刷新失败，正在使用本周上次成功获取的数据，统计截止时间保持不变。<\/div>/,
  );

  accountUsageResponse = {
    status: "ok",
    stale: true,
    planType: "plus",
    fetchedAt: staleFetchedAt,
    primary: { usedPercent: 35, windowMinutes: 10080, resetsAt },
  };
  await runtime.window.__codeyRefreshAccountUsage();
  assert.equal(usage.dataset.codeyState, "stale");
  assert.equal(usage.title, "官方账号额度暂时无法更新，当前显示上次获取结果");
  assert.match(
    usage.innerHTML,
    /<div class="codey-usage-details-notice" data-tone="warning">官方账号额度暂时无法更新，当前显示上次获取结果<\/div>/,
  );

  accountUsageResponse = {
    status: "ok",
    planType: "plus",
    fetchedAt: freshFetchedAt,
    primary: { usedPercent: 20, windowMinutes: 10080, resetsAt },
  };
  await runtime.window.__codeyRefreshAccountUsage();

  assert.equal(usage.dataset.codeyState, "ready");
  assert.equal(usage.title, "");
  assert.equal(usage.hasAttribute("title"), false);
  assert.match(usage.getAttribute("aria-label"), /周额度剩余 80%/);
  assert.doesNotMatch(usage.getAttribute("aria-label"), /刷新失败|上次结果|凭据/);
  assert.doesNotMatch(usage.innerHTML, /codey-usage-details-notice|刷新失败|暂时无法更新/);
  assert.ok(
    usage.innerHTML.includes(
      `<span class="codey-usage-details-updated">更新于 ${formatExpectedFetchedTime(freshFetchedAt)}</span>`,
    ),
  );
});

test("stale account usage with credential_rejected reason surfaces credential warning and clears on recovery", async () => {
  const runtime = createRuntime();
  mountAccountUsageSidebar(runtime);

  const fetchedAt = Math.floor(new Date(2026, 4, 10, 14, 5).getTime() / 1000);
  const resetsAt = Math.floor(Date.now() / 1000) + 2 * 24 * 3600;
  let accountUsageResponse = {
    status: "ok",
    stale: true,
    reason: "credential_rejected",
    planType: "pro",
    fetchedAt,
    primary: { usedPercent: 50, windowMinutes: 10080, resetsAt },
  };

  runtime.window.__codeyReadAccountRateLimits = async () => ({ status: "unavailable" });
  runtime.window.__codexSessionDeleteBridge = async (path) => {
    if (path === "/account/usage") return accountUsageResponse;
    return { status: "ok" };
  };

  await runtime.window.__codeyRefreshAccountUsage();

  const usage = runtime.document.getElementById("codey-account-usage");
  assert.ok(usage);
  assert.equal(usage.dataset.codeyState, "stale");
  assert.match(usage.title, /凭据.*失效/);
  assert.match(usage.getAttribute("aria-label"), /；账号凭据可能已失效，显示上次结果$/);
  assert.match(
    usage.innerHTML,
    /<div class="codey-usage-details-notice" data-tone="critical">[^<]*凭据[^<]*失效[^<]*<\/div>/,
  );
  assert.ok(
    usage.innerHTML.includes(
      `<span class="codey-usage-details-updated">更新于 ${formatExpectedFetchedTime(fetchedAt)}</span>`,
    ),
  );

  accountUsageResponse = {
    status: "ok",
    stale: true,
    reason: "official_account_credential_rejected",
    message: "额度刷新失败，正在使用本周上次成功获取的数据，统计截止时间保持不变。",
    planType: "pro",
    fetchedAt,
    primary: { usedPercent: 50, windowMinutes: 10080, resetsAt },
  };
  await runtime.window.__codeyRefreshAccountUsage();
  assert.equal(usage.dataset.codeyState, "stale");
  assert.match(usage.title, /凭据.*失效/);
  assert.match(usage.title, /额度刷新失败/);
  assert.match(usage.getAttribute("aria-label"), /；账号凭据可能已失效，显示上次结果$/);
  assert.match(
    usage.innerHTML,
    /<div class="codey-usage-details-notice" data-tone="critical">官方账号凭据可能已失效；额度刷新失败，正在使用本周上次成功获取的数据，统计截止时间保持不变。<\/div>/,
  );

  accountUsageResponse = {
    status: "ok",
    planType: "pro",
    fetchedAt: fetchedAt + 120,
    primary: { usedPercent: 48, windowMinutes: 10080, resetsAt },
  };
  await runtime.window.__codeyRefreshAccountUsage();
  assert.equal(usage.dataset.codeyState, "ready");
  assert.equal(usage.title, "");
  assert.equal(usage.hasAttribute("title"), false);
  assert.doesNotMatch(usage.getAttribute("aria-label"), /凭据|失效|上次结果/);
  assert.doesNotMatch(usage.innerHTML, /codey-usage-details-notice|凭据/);
});

test("config change discards the quota request started for the previous account and rechecks at once", async () => {
  const runtime = createRuntime();
  mountAccountUsageSidebar(runtime);
  const resetsAt = Math.floor(Date.now() / 1000) + 3 * 24 * 3600;
  const pending = [];
  runtime.window.__codexSessionDeleteBridge = async (path) => (path === "/account/usage"
    ? new Promise((resolve, reject) => pending.push({ resolve, reject }))
    : { status: "ok" });
  const quota = (usedPercent) => ({
    status: "ok",
    planType: "plus",
    primary: { usedPercent, windowMinutes: 10080, resetsAt },
  });
  const label = () => runtime.document.getElementById("codey-account-usage")?.getAttribute("aria-label") || "";
  const changeConfig = () => runtime.windowListeners.get("codey:config-changed")({ detail: { config: {} } });

  for (const settleOldRequest of [
    ({ resolve }) => resolve(quota(35)),
    ({ reject }) => reject(new Error("previous account failed")),
  ]) {
    runtime.document.getElementById("codey-account-usage")?.remove();
    const previous = runtime.window.__codeyRefreshAccountUsage();
    changeConfig();
    runtime.timers.clear();
    settleOldRequest(pending.shift());
    assert.equal(await previous, null);
    assert.equal(label(), "", "the previous account's result must not be shown");
    assert.ok([...runtime.timers.values()].some(({ delay }) => delay === 0), "the current account should be checked at once");

    const current = runtime.window.__codeyRefreshAccountUsage();
    pending.shift().resolve(quota(20));
    await current;
    assert.match(label(), /周额度剩余 80%/);
  }
});

test("error after fresh ok keeps stale state across sidebar DOM removal and syncAccountUsageMount remounts", async () => {
  const runtime = createRuntime();
  const firstSidebar = mountAccountUsageSidebar(runtime);

  const initialFetchedAt = Math.floor(new Date(2026, 4, 10, 16, 30).getTime() / 1000);
  const recoveredFetchedAt = Math.floor(new Date(2026, 4, 10, 16, 45).getTime() / 1000);
  const resetsAt = Math.floor(Date.now() / 1000) + 5 * 3600;
  let accountUsageResponse = {
    status: "ok",
    planType: "plus",
    fetchedAt: initialFetchedAt,
    primary: { usedPercent: 30, windowMinutes: 10080, resetsAt },
    secondary: { usedPercent: 10, windowMinutes: 300, resetsAt },
  };

  runtime.window.__codeyReadAccountRateLimits = async () => ({ status: "unavailable" });
  runtime.window.__codexSessionDeleteBridge = async (path) => {
    if (path === "/account/usage") {
      if (accountUsageResponse instanceof Error) throw accountUsageResponse;
      return accountUsageResponse;
    }
    return { status: "ok" };
  };

  await runtime.window.__codeyRefreshAccountUsage();
  const initialUsage = runtime.document.getElementById("codey-account-usage");
  assert.ok(initialUsage);
  assert.equal(initialUsage.dataset.codeyState, "ready");
  assert.equal(initialUsage.hasAttribute("title"), false);

  accountUsageResponse = { status: "error", message: "network down" };
  await runtime.window.__codeyRefreshAccountUsage();
  assert.equal(initialUsage.dataset.codeyState, "stale");
  assert.equal(initialUsage.title, "network down");
  assert.equal(initialUsage.getAttribute("title"), "network down");
  assert.match(initialUsage.getAttribute("aria-label"), /；刷新失败，显示上次结果$/);
  assert.match(
    initialUsage.innerHTML,
    /<div class="codey-usage-details-notice" data-tone="warning">network down<\/div>/,
  );

  runtime.timers.clear();
  firstSidebar.sidebarRoot.remove();
  assert.equal(runtime.document.getElementById("codey-account-usage"), null);

  const secondSidebar = mountAccountUsageSidebar(runtime);
  runtime.bootstrap.handler([
    childListMutation(
      runtime.documentElement,
      [secondSidebar.sidebarRoot],
      [firstSidebar.sidebarRoot],
    ),
  ]);
  const scanTimer = [...runtime.timers.values()].find(({ delay }) => delay === 60);
  assert.ok(scanTimer, "sidebar replacement should schedule scan -> syncAccountUsageMount");
  runtime.timers.clear();
  scanTimer.callback();

  const remountedUsage = runtime.document.getElementById("codey-account-usage");
  assert.ok(remountedUsage, "syncAccountUsageMount should remount usage widget");
  assert.notEqual(remountedUsage, initialUsage);
  assert.equal(remountedUsage.parentElement, secondSidebar.footerHost);
  assert.equal(remountedUsage.dataset.codeyState, "stale");
  assert.equal(remountedUsage.title, "network down");
  assert.equal(remountedUsage.getAttribute("title"), "network down");
  assert.match(remountedUsage.getAttribute("aria-label"), /；刷新失败，显示上次结果$/);
  assert.match(
    remountedUsage.innerHTML,
    /<div class="codey-usage-details-notice" data-tone="warning">network down<\/div>/,
  );
  assert.ok(
    remountedUsage.innerHTML.includes(
      `<span class="codey-usage-details-updated">更新于 ${formatExpectedFetchedTime(initialFetchedAt)}</span>`,
    ),
  );

  secondSidebar.sidebarRoot.remove();
  accountUsageResponse = new Error("bridge timeout while unmounted");
  await runtime.window.__codeyRefreshAccountUsage();
  const thirdSidebar = mountAccountUsageSidebar(runtime);
  runtime.window.__codeyRendererScan();
  const thirdUsage = runtime.document.getElementById("codey-account-usage");
  assert.ok(thirdUsage);
  assert.equal(thirdUsage.parentElement, thirdSidebar.footerHost);
  assert.equal(thirdUsage.dataset.codeyState, "stale");
  assert.equal(thirdUsage.title, "bridge timeout while unmounted");

  accountUsageResponse = {
    status: "ok",
    planType: "plus",
    fetchedAt: recoveredFetchedAt,
    primary: { usedPercent: 25, windowMinutes: 10080, resetsAt },
  };
  await runtime.window.__codeyRefreshAccountUsage();
  assert.equal(thirdUsage.dataset.codeyState, "ready");
  assert.equal(thirdUsage.title, "");
  assert.equal(thirdUsage.hasAttribute("title"), false);
  assert.doesNotMatch(thirdUsage.getAttribute("aria-label"), /刷新失败|上次结果/);
  assert.doesNotMatch(thirdUsage.innerHTML, /codey-usage-details-notice|network down|bridge timeout/);

  thirdSidebar.sidebarRoot.remove();
  const fourthSidebar = mountAccountUsageSidebar(runtime);
  runtime.window.__codeyRendererScan();
  const fourthUsage = runtime.document.getElementById("codey-account-usage");
  assert.ok(fourthUsage);
  assert.equal(fourthUsage.parentElement, fourthSidebar.footerHost);
  assert.equal(fourthUsage.dataset.codeyState, "ready");
  assert.equal(fourthUsage.hasAttribute("title"), false);
});

test("self-inserted sidebar footer button mutations stay no-ops while native footer button changes schedule a scan", () => {
  const runtime = createRuntime();
  const navRoot = runtime.body.appendChild(new FakeElement("div", {
    attributes: { "data-sidebar-navigation-root": "" },
  }));
  const footer = navRoot.appendChild(new FakeElement("div", {
    attributes: { class: "relative z-20 shrink-0" },
  }));
  const selfButton = new FakeElement("button");
  selfButton.id = "codey-settings-button";
  footer.appendChild(selfButton);

  runtime.bootstrap.handler([childListMutation(footer, [selfButton])]);
  assert.equal(runtime.timers.size, 0, "inserting #codey-settings-button must not trigger a remount scan");

  const nativeFooterButton = footer.appendChild(new FakeElement("button"));
  runtime.bootstrap.handler([childListMutation(footer, [nativeFooterButton])]);
  assert.equal(runtime.timers.size, 1, "adding a native sidebar footer button must schedule a scan");
});

test("mounts account usage into empty 26.1201 shrink-0 sidebar footer slot and keeps it before native banners", async () => {
  const runtime = createRuntime();
  const navRoot = runtime.documentElement.appendChild(new FakeElement("div", {
    attributes: { "data-sidebar-navigation-root": "" },
  }));
  const contents = navRoot.appendChild(new FakeElement("div", {
    attributes: { class: "contents" },
  }));
  const sidebarNav = contents.appendChild(new FakeElement("nav"));
  sidebarNav.appendChild(new FakeElement("div", {
    attributes: { "data-app-action-sidebar-scroll": "" },
  }));
  const footerSlot = contents.appendChild(new FakeElement("div", {
    attributes: { class: "relative z-20 shrink-0" },
  }));
  footerSlot._boundingClientRect = {
    x: 0,
    y: 0,
    top: 0,
    left: 0,
    right: 240,
    bottom: 0,
    width: 240,
    height: 0,
  };
  runtime.window.getComputedStyle = (element) => (
    element === footerSlot
      ? { display: "block", visibility: "visible", position: "relative", bottom: "auto", flexShrink: "0" }
      : { display: "flex", visibility: "visible", position: "static", bottom: "auto", flexShrink: "1" }
  );

  const resetsAt = Math.floor(Date.now() / 1000) + 4 * 3600;
  runtime.window.__codeyReadAccountRateLimits = async () => ({ status: "unavailable" });
  runtime.window.__codexSessionDeleteBridge = async (path) => (
    path === "/account/usage"
      ? {
          status: "ok",
          planType: "pro",
          fetchedAt: Math.floor(Date.now() / 1000),
          primary: { usedPercent: 20, windowMinutes: 10080, resetsAt },
        }
      : { status: "ok" }
  );

  await runtime.window.__codeyRefreshAccountUsage();
  const usage = runtime.document.getElementById("codey-account-usage");
  assert.ok(usage, "usage block should mount into empty relative shrink-0 footer slot");
  assert.equal(usage.parentElement, footerSlot);
  assert.equal(footerSlot.getAttribute("data-codey-usage-host"), "true");
  assert.deepEqual(footerSlot.children, [usage]);

  const appendedBanner = footerSlot.appendChild(new FakeElement("div"));
  runtime.window.__codeyRendererScan();
  assert.deepEqual(footerSlot.children, [usage, appendedBanner]);

  appendedBanner.remove();
  const prependedBanner = new FakeElement("div");
  footerSlot.insertBefore(prependedBanner, usage);
  runtime.window.__codeyRendererScan();
  assert.deepEqual(footerSlot.children, [usage, prependedBanner]);
});

test("climbs single-child wrapper around sidebar nav to locate sibling footer slot", async () => {
  const runtime = createRuntime();
  const navRoot = runtime.documentElement.appendChild(new FakeElement("div", {
    attributes: { "data-sidebar-navigation-root": "" },
  }));
  const contents = navRoot.appendChild(new FakeElement("div", {
    attributes: { class: "contents" },
  }));
  const navWrapper = contents.appendChild(new FakeElement("div"));
  const sidebarNav = navWrapper.appendChild(new FakeElement("nav"));
  sidebarNav.appendChild(new FakeElement("div", {
    attributes: { "data-app-action-sidebar-scroll": "" },
  }));
  const footerSlot = contents.appendChild(new FakeElement("div", {
    attributes: { class: "relative z-20 shrink-0" },
  }));
  runtime.window.getComputedStyle = (element) => (
    element === footerSlot
      ? { display: "block", visibility: "visible", position: "relative", bottom: "auto", flexShrink: "0" }
      : { display: "flex", visibility: "visible", position: "static", bottom: "auto", flexShrink: "1" }
  );

  const resetsAt = Math.floor(Date.now() / 1000) + 4 * 3600;
  runtime.window.__codeyReadAccountRateLimits = async () => ({ status: "unavailable" });
  runtime.window.__codexSessionDeleteBridge = async (path) => (
    path === "/account/usage"
      ? {
          status: "ok",
          planType: "plus",
          fetchedAt: Math.floor(Date.now() / 1000),
          primary: { usedPercent: 35, windowMinutes: 10080, resetsAt },
        }
      : { status: "ok" }
  );

  await runtime.window.__codeyRefreshAccountUsage();
  const usage = runtime.document.getElementById("codey-account-usage");
  assert.ok(usage, "usage block should mount after climbing single-child nav wrapper");
  assert.equal(usage.parentElement, footerSlot);
  assert.equal(footerSlot.getAttribute("data-codey-usage-host"), "true");
});

test("sidebar footer mutations ignore self-inserted #codey-settings-button and rescan native quota changes before and after session tools load", async () => {
  const runtime = createRuntime();
  const navRoot = runtime.documentElement.appendChild(new FakeElement("div", {
    attributes: { "data-sidebar-navigation-root": "" },
  }));
  const contents = navRoot.appendChild(new FakeElement("div", {
    attributes: { class: "contents" },
  }));
  const sidebarNav = contents.appendChild(new FakeElement("nav"));
  sidebarNav.appendChild(new FakeElement("div", {
    attributes: { "data-app-action-sidebar-scroll": "" },
  }));
  const footerSlot = contents.appendChild(new FakeElement("div", {
    attributes: { class: "relative z-20 shrink-0" },
  }));
  const footerCard = footerSlot.appendChild(new FakeElement("div", {
    attributes: { class: "relative shrink-0 w-full" },
  }));
  const row = footerCard.appendChild(new FakeElement("div", {
    attributes: { class: "flex items-center h-toolbar gap-2 px-row-x" },
  }));
  const leading = row.appendChild(new FakeElement("div", {
    attributes: { class: "min-w-0 flex-1" },
  }));
  const sidebarItem = leading.appendChild(new FakeElement("div", {
    attributes: { class: "flex min-w-0 flex-1 items-center sidebar-item" },
  }));
  const profileButton = sidebarItem.appendChild(new FakeElement("button", {
    attributes: { "aria-label": "打开个人资料菜单" },
  }));
  assert.ok(profileButton);
  const trailing = row.appendChild(new FakeElement("div", {
    attributes: { class: "flex items-center empty:hidden gap-1 pe-row-x" },
  }));

  const resetsAt = Math.floor(Date.now() / 1000) + 4 * 3600;
  runtime.window.__codeyReadAccountRateLimits = async () => ({ status: "unavailable" });
  runtime.window.__codexSessionDeleteBridge = async (path) => (
    path === "/account/usage"
      ? {
          status: "ok",
          planType: "plus",
          fetchedAt: Math.floor(Date.now() / 1000),
          primary: { usedPercent: 35, windowMinutes: 10080, resetsAt },
        }
      : { status: "ok" }
  );

  await runtime.window.__codeyRefreshAccountUsage();
  runtime.window.__codeyRendererScan();
  const button = runtime.document.getElementById("codey-settings-button");
  assert.ok(button);
  assert.equal(button.parentElement, trailing);
  assert.equal(footerSlot.getAttribute("data-codey-usage-host"), "true");

  // Self-inserting #codey-settings-button inside [data-codey-usage-host] must not trigger a remount timer.
  runtime.timers.clear();
  runtime.bootstrap.handler([childListMutation(trailing, [button])]);
  assert.equal(runtime.timers.size, 0, "self-inserted #codey-settings-button in sidebar footer must not schedule a scan");

  // Native Suspense fallback inserted into trailing during bootstrap schedules a scan and anchors to its left.
  const quotaFallback = new FakeElement("button", {
    attributes: { "aria-hidden": "true", "data-uniform": "" },
  });
  trailing.insertBefore(quotaFallback, button);
  runtime.bootstrap.handler([childListMutation(trailing, [quotaFallback])]);
  assert.equal(runtime.timers.size, 1, "native quota fallback added to sidebar footer must schedule a scan");
  for (const timer of [...runtime.timers.values()]) timer.callback();
  runtime.timers.clear();
  assert.deepEqual(trailing.children, [button, quotaFallback]);

  // After session tools disconnect bootstrap, openStateObserver still re-anchors when Suspense swaps to the real quota button.
  await runtime.window.__codeyLoadSessionTools();
  assert.equal(runtime.bootstrap.disconnected, true);
  const openStateSubscriber = runtime.subscribers.find(
    (entry) => entry !== runtime.bootstrap && !entry.disconnected,
  );
  assert.ok(openStateSubscriber);

  const resolvedQuota = new FakeElement("button", {
    attributes: { "aria-label": "用量", "data-uniform": "" },
  });
  quotaFallback.remove();
  trailing.insertBefore(resolvedQuota, button);
  runtime.timers.clear();
  openStateSubscriber.handler([childListMutation(trailing, [resolvedQuota], [quotaFallback])]);
  assert.equal(runtime.timers.size, 1, "post-bootstrap sidebar footer quota swap must schedule a scan");
  for (const timer of [...runtime.timers.values()]) timer.callback();
  runtime.timers.clear();
  assert.deepEqual(trailing.children, [button, resolvedQuota]);
});

test("bootstrap keeps remote hosts separate and reports MCP reload errors without a second dispatch", async () => {
  const { window } = createRuntime();
  const attempts = [];
  const clients = window.__codeyAppServerRequestClients = new Map([
    ["remote", { sendRequest: method => attempts.push(method) }],
  ]);
  assert.equal(window.__codeySharedRuntime.appServerRequestClient(), null);
  const local = {
    sendRequest: async (method) => { attempts.push(method); throw new Error("MCP reload rejected"); },
  };
  clients.set("local", local);
  assert.equal(window.__codeySharedRuntime.appServerRequestClient(), local);
  await assert.rejects(window.__codeyReloadMcpServers(), /MCP reload rejected/);
  assert.deepEqual(attempts, ["config/mcpServer/reload"]);
  clients.delete("local");
  assert.equal(window.__codeySharedRuntime.appServerRequestClient(), null);
});

test("direct App Server RPC usage fallback and MCP reload dispose Cap'n Web RpcPromise handles", async () => {
  const runtime = createRuntime();
  const requests = [];
  let disposedCount = 0;
  const resetsAt = Math.floor(Date.now() / 1000) + 3600;
  runtime.window.__codeyAppServerRequestClients = new Map([
    ["local", {
      sendRequest(method, params) {
        requests.push([method, params]);
        const value = method === "account/rateLimits/read"
          ? {
              rateLimits: {
                planType: "plus",
                primary: { usedPercent: 20, windowDurationMins: 300, resetsAt },
                secondary: { usedPercent: 40, windowDurationMins: 10080, resetsAt },
              },
            }
          : {};
        const pending = Promise.resolve(value);
        pending[runtime.disposeSymbol] = () => {
          disposedCount += 1;
        };
        return pending;
      },
    }],
  ]);
  const storedSnapshots = [];
  runtime.window.__codexSessionDeleteBridge = async (path, payload) => {
    if (path === "/account/usage") return { status: "error", authGeneration: 7, message: "stale" };
    if (path === "/api/store_official_account_usage") {
      storedSnapshots.push(payload);
      return { status: "ok" };
    }
    return { status: "ok" };
  };

  const usageResult = await runtime.window.__codeyRefreshAccountUsage();
  assert.equal(usageResult.status, "ok");
  assert.equal(usageResult.authGeneration, 7);
  assert.equal(storedSnapshots.length, 1);

  const reloadResult = await runtime.window.__codeyReloadMcpServers();
  assert.equal(reloadResult?.ok, true);
  assert.deepEqual(
    requests.map(([method, params]) => [method, params === undefined ? undefined : { ...params }]),
    [
      ["account/rateLimits/read", undefined],
      ["config/mcpServer/reload", {}],
    ],
  );
  assert.equal(disposedCount, 2, "both direct RPC calls must invoke Symbol.dispose");
});

test("hosted account/rateLimits/read business rejection does not load session tools or retry, and observers include aria-modal and hidden", async () => {
  const runtime = createRuntime();
  assert.ok(
    runtime.bootstrap.options.attributeFilter.includes("aria-modal"),
    "bootstrapMutationOptions must include aria-modal",
  );

  runtime.window.__codeySessionToolsInjectLoaded = false;
  runtime.window.__codeyAppServerManagerHosted = true;
  let rateLimitCalls = 0;
  let disposedCount = 0;
  let fallbackReads = 0;
  const bridgePaths = [];
  runtime.window.__codeyReadAccountRateLimits = async () => {
    fallbackReads += 1;
    return { status: "ok" };
  };
  runtime.window.__codeyAppServerRequestClients = new Map([
    ["local", {
      sendRequest(method) {
        if (method === "account/rateLimits/read") rateLimitCalls += 1;
        const pending = Promise.reject(new Error("401 unauthorized"));
        pending[runtime.disposeSymbol] = () => { disposedCount += 1; };
        return pending;
      },
    }],
  ]);
  runtime.window.__codexSessionDeleteBridge = async (path) => {
    bridgePaths.push(path);
    if (path === "/account/usage") return { status: "error", message: "backend-error" };
    return { status: "ok" };
  };

  const result = await runtime.window.__codeyRefreshAccountUsage();
  assert.equal(result.status, "error");
  assert.equal(rateLimitCalls, 1, "active hosted client must only send account/rateLimits/read once");
  assert.equal(disposedCount, 1, "rejected RpcPromise handle must still be disposed");
  assert.equal(fallbackReads, 0, "hosted business error must not fall back to __codeyReadAccountRateLimits");
  assert.deepEqual(bridgePaths, ["/account/usage"], "hosted business error must not trigger session tools lazy load");

  // Verify openStateMutationOptions includes hidden and footer hidden toggles schedule a scan after bootstrap disconnects.
  runtime.window.__codeySessionToolsInjectLoaded = true;
  await runtime.window.__codeyLoadSessionTools();
  const openStateSubscriber = runtime.subscribers.find(
    (entry) => entry !== runtime.bootstrap && !entry.disconnected,
  );
  assert.ok(openStateSubscriber);
  assert.ok(
    openStateSubscriber.options.attributeFilter.includes("hidden"),
    "openStateMutationOptions must include hidden",
  );
  const navRoot = runtime.documentElement.appendChild(new FakeElement("div", {
    attributes: { "data-sidebar-navigation-root": "" },
  }));
  const footer = navRoot.appendChild(new FakeElement("div", {
    attributes: { class: "relative z-20 shrink-0" },
  }));
  runtime.timers.clear();
  openStateSubscriber.handler([attributeMutation(footer, "hidden")]);
  assert.equal(runtime.timers.size, 1, "hidden attribute change on sidebar footer must schedule a rescan");
});



