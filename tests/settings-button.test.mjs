import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

import { FakeElementCore } from "./helpers/fake-element.mjs";

const source = readFileSync(new URL("../public/renderer-inject.js", import.meta.url), "utf8");
const bridgeSource = readFileSync(new URL("../public/codey-bridge.js", import.meta.url), "utf8");

const runRenderer = (sandbox) => {
  const context = vm.createContext(sandbox);
  vm.runInContext(bridgeSource, context);
  vm.runInContext(source, context);
};

// Boots the renderer with a controllable scan timer. When subscribers are
// requested, the bridge's dispatcher is replaced so a test can drive the
// bootstrap handler directly, the way a real MutationObserver would.
const createRendererSandbox = ({ documentElement, header, rail = null }) => {
  const timers = new Map();
  let timerSequence = 0;
  const document = {
    body: new FakeElement("body"),
    documentElement,
    createElement: (tag) => new FakeElement(tag),
    getElementById: (id) => documentElement.querySelector(`#${id}`),
    // document.querySelector only ever returns elements that are still in the
    // document tree, so a detached rail must not satisfy the lookup.
    querySelector: (selector) =>
      rail && rail.isConnected === true && String(selector).includes("data-app-navigation-rail")
        ? rail
        : null,
    querySelectorAll: (selector) => selector === "header" ? [header] : [],
  };
  const window = {
    addEventListener() {},
    clearTimeout: (id) => timers.delete(id),
    dispatchEvent() {},
    getComputedStyle: () => ({ display: "flex", visibility: "visible" }),
    localStorage: { getItem: () => null, key: () => null, length: 0, setItem() {} },
    setTimeout: (handler) => {
      timerSequence += 1;
      timers.set(timerSequence, handler);
      return timerSequence;
    },
  };
  window.window = window;
  return { document, timers, window };
};

const runRendererInShell = ({ document, subscribers = null, timers, window }) => {
  const context = vm.createContext({
    console, document, HTMLElement: FakeElement, location: { pathname: "/", search: "" },
    MutationObserver: class { disconnect() {} observe() {} }, URLSearchParams, window,
  });
  vm.runInContext(bridgeSource, context);
  if (subscribers) {
    window.__codeyMutationDispatcher = {
      snapshot: () => ({ observerInstalled: true }),
      subscribe: (handler, options) => {
        subscribers.push({ handler, options });
        return () => {};
      },
    };
  }
  vm.runInContext(source, context);
  timers.clear();
};

class FakeElement extends FakeElementCore {
  get firstElementChild() { return this.children[0] || null; }
  constructor(tagName = "div", { visible = true, right = 100, width = right, height = 46, top = 0 } = {}) {
    super(tagName);
    this.right = right;
    this.width = width;
    this.height = height;
    this.top = top;
    this.visible = visible;
    this.rectReads = 0;
  }

  insertBefore(child, before) {
    child.remove();
    const index = this.children.indexOf(before);
    assert.notEqual(index, -1);
    child.parentElement = this;
    child.isConnected = true;
    this.children.splice(index, 0, child);
    return child;
  }

  getBoundingClientRect() {
    this.rectReads += 1;
    return this.visible
      ? {
          bottom: this.top + this.height,
          height: this.height,
          left: this.right - this.width,
          right: this.right,
          top: this.top,
          width: this.width,
        }
      : { bottom: 0, height: 0, left: 0, right: 0, top: 0, width: 0 };
  }

  getClientRects() {
    return this.visible ? [this.getBoundingClientRect()] : [];
  }

}

test("mounts above the native help entry in the navigation rail footer", () => {
  const header = new FakeElement("header", { right: 1200 });
  header.appendChild(new FakeElement("button", { right: 1192, width: 28 }));
  const rail = new FakeElement("nav", { right: 52, width: 52, height: 846, top: 44 });
  rail.setAttribute("data-app-navigation-rail", "true");
  const scroller = new FakeElement("div", { right: 46, width: 40, height: 750, top: 50 });
  const cluster = new FakeElement("div", { right: 44, width: 36, height: 80, top: 806 });
  const stack = new FakeElement("div", { right: 44, width: 36, height: 80, top: 806 });
  const helpSlot = new FakeElement("span", { right: 44, width: 36, height: 36, top: 806 });
  const help = new FakeElement("button", { right: 44, width: 36, height: 36, top: 806 });
  help.setAttribute("aria-label", "帮助菜单");
  const profileSlot = new FakeElement("span", { right: 44, width: 36, height: 36, top: 850 });
  const profile = new FakeElement("button", { right: 44, width: 36, height: 36, top: 850 });
  profile.setAttribute("aria-label", "打开个人资料菜单");
  helpSlot.appendChild(help);
  profileSlot.appendChild(profile);
  stack.append(helpSlot, profileSlot);
  cluster.appendChild(stack);
  rail.append(scroller, cluster);
  const documentElement = new FakeElement("html");
  documentElement.append(header, rail);
  const { document, timers, window } = createRendererSandbox({ documentElement, header, rail });
  runRendererInShell({ document, timers, window });

  const button = document.getElementById("codey-settings-button");
  assert.equal(button.parentElement, stack);
  assert.equal(button.dataset.codeyRailSlot, "true");
  assert.equal(button.hasAttribute("data-codey-native-slot"), false);
  assert.equal(stack.children[0], button, "the Codey entry sits above the help entry");
  assert.equal(button.nextElementSibling, helpSlot);
  assert.equal(document.getElementById("codey-settings-button-measure"), null);
  assert.equal(header.querySelector("#codey-settings-button"), null, "the header keeps only native actions");

  const reads = rail.rectReads;
  window.__codeyRendererScan();
  assert.equal(rail.rectReads, reads, "stable rail mounts skip geometry reads");

  // React can rebuild the footer stack while keeping the rail element alive.
  const replacement = new FakeElement("div", { right: 44, width: 36, height: 80, top: 806 });
  const replacementHelp = new FakeElement("button", { right: 44, width: 36, height: 36, top: 806 });
  replacementHelp.setAttribute("aria-label", "帮助菜单");
  replacement.appendChild(replacementHelp);
  stack.remove();
  cluster.appendChild(replacement);
  window.__codeyRendererInvalidateHeaderMount();
  window.__codeyRendererScan();
  assert.equal(document.getElementById("codey-settings-button").parentElement, replacement);
  assert.equal(replacement.children[0], document.getElementById("codey-settings-button"));

  // A rebuilding rail must not move the entry back into the header.
  rail.remove();
  window.__codeyRendererInvalidateHeaderMount();
  window.__codeyRendererScan();
  assert.equal(document.getElementById("codey-settings-button"), null);
  assert.equal(header.querySelector("#codey-settings-button"), null);
  documentElement.appendChild(rail);
  window.__codeyRendererScan();
  assert.equal(document.getElementById("codey-settings-button").parentElement, replacement);
});

const createProfileRailFixture = ({ label = "打开个人资料菜单", attach = true, profileVisible = true } = {}) => {
  const header = new FakeElement("header", { right: 1200 });
  header.appendChild(new FakeElement("button", { right: 1192, width: 28 }));
  const rail = new FakeElement("nav", { right: 52, width: 52, height: 846, top: 44 });
  rail.setAttribute("data-app-navigation-rail", "true");
  const cluster = new FakeElement("div", { right: 44, width: 36, height: 36, top: 850 });
  const stack = new FakeElement("div", { right: 44, width: 36, height: 36, top: 850 });
  const profileSlot = new FakeElement("span");
  const profile = new FakeElement("button", { visible: profileVisible });
  profile.setAttribute("aria-label", label);
  profileSlot.appendChild(profile);
  stack.appendChild(profileSlot);
  cluster.appendChild(stack);
  rail.appendChild(cluster);
  const documentElement = new FakeElement("html");
  documentElement.appendChild(header);
  if (attach) documentElement.appendChild(rail);
  const sandbox = createRendererSandbox({ documentElement, header, rail });
  runRendererInShell(sandbox);
  return { ...sandbox, documentElement, header, rail, stack, profile, profileSlot };
};

test("mounts above the profile menu when the navigation rail has no help entry", () => {
  for (const label of ["打开个人资料菜单", "Open profile menu"]) {
    const { document, header, stack, profileSlot, window } = createProfileRailFixture({ label });
    const button = document.getElementById("codey-settings-button");
    assert.ok(button);
    assert.equal(button.parentElement, stack);
    assert.equal(button.nextElementSibling, profileSlot);
    assert.equal(button.dataset.codeyRailSlot, "true");
    assert.equal(header.querySelector("#codey-settings-button"), null);
    window.__codeyRendererScan();
    assert.equal(document.getElementById("codey-settings-button"), button);
  }
});

test("waits for a visible footer entry instead of falling back to the header", () => {
  const { document, header, profile, stack, window } = createProfileRailFixture({ profileVisible: false });
  assert.equal(document.getElementById("codey-settings-button"), null);
  assert.equal(header.querySelector("#codey-settings-button"), null);
  profile.visible = true;
  window.__codeyRendererScan();
  assert.equal(document.getElementById("codey-settings-button").parentElement, stack);
});

test("keeps the rail entry while Codex marks the rail aria-hidden for a modal", () => {
  const { document, header, rail, stack, window } = createProfileRailFixture();
  const button = document.getElementById("codey-settings-button");
  assert.equal(button.parentElement, stack);
  // Codex 的模态对话框只给背景内容补 aria-hidden，图标栏布局不变，入口应保持挂载。
  rail.setAttribute("aria-hidden", "true");
  window.__codeyRendererScan();
  assert.equal(document.getElementById("codey-settings-button"), button);
  assert.equal(button.parentElement, stack);
  assert.equal(header.querySelector("#codey-settings-button"), null);
  // 模态期间 React 重建底部堆栈时，入口也能直接挂回新容器。
  const replacement = new FakeElement("div", { right: 44, width: 36, height: 36, top: 850 });
  const replacementSlot = new FakeElement("span", { right: 44, width: 36, height: 36, top: 850 });
  const replacementProfile = new FakeElement("button", { right: 44, width: 36, height: 36, top: 850 });
  replacementProfile.setAttribute("aria-label", "打开个人资料菜单");
  replacementSlot.appendChild(replacementProfile);
  replacement.appendChild(replacementSlot);
  stack.remove();
  rail.children.at(-1).appendChild(replacement);
  window.__codeyRendererScan();
  const remounted = document.getElementById("codey-settings-button");
  assert.ok(remounted);
  assert.equal(remounted.parentElement, replacement);
  assert.equal(remounted.nextElementSibling, replacementSlot);
  rail.removeAttribute("aria-hidden");
  window.__codeyRendererScan();
  assert.equal(document.getElementById("codey-settings-button"), remounted);
  // 真实隐藏（hidden）的图标栏仍然不算可用挂载。
  rail.setAttribute("hidden", "");
  window.__codeyRendererScan();
  assert.equal(document.getElementById("codey-settings-button"), null);
  rail.removeAttribute("hidden");
  window.__codeyRendererScan();
  const restored = document.getElementById("codey-settings-button");
  assert.ok(restored);
  assert.equal(restored.parentElement, replacement);
});

test("renders weekly and optional five-hour usage above the sidebar account", async () => {
  const rail = new FakeElement("nav", { right: 52, width: 52, height: 800, top: 44 });
  rail.setAttribute("data-app-navigation-rail", "true");
  const railCluster = new FakeElement("div", { right: 44, width: 36, height: 36, top: 750 });
  const railStack = new FakeElement("div", { right: 44, width: 36, height: 36, top: 750 });
  const railProfileSlot = new FakeElement("span", { right: 44, width: 36, height: 36, top: 750 });
  const railProfile = new FakeElement("button", { right: 44, width: 36, height: 36, top: 750 });
  railProfile.setAttribute("aria-label", "打开个人资料菜单");
  railProfileSlot.appendChild(railProfile);
  railStack.appendChild(railProfileSlot);
  railCluster.appendChild(railStack);
  rail.appendChild(railCluster);

  const sidebarRoot = new FakeElement("div", {
    right: 320,
    width: 320,
    height: 800,
  });
  const sidebarNavigation = new FakeElement("nav", {
    right: 320,
    width: 320,
    height: 720,
  });
  const sidebarScroll = new FakeElement("div", {
    right: 320,
    width: 320,
    height: 620,
  });
  sidebarScroll.setAttribute("data-app-action-sidebar-scroll", "");
  sidebarNavigation.appendChild(sidebarScroll);
  const sidebarFooterHost = new FakeElement("div", {
    right: 320,
    width: 320,
    height: 64,
    top: 736,
  });
  const nativeProfileFooter = new FakeElement("div", {
    right: 320,
    width: 320,
    height: 64,
    top: 736,
  });
  nativeProfileFooter.appendChild(new FakeElement("button", {
    right: 220,
    width: 200,
    height: 40,
    top: 748,
  }));
  sidebarFooterHost.appendChild(nativeProfileFooter);
  sidebarRoot.appendChild(sidebarNavigation);
  sidebarRoot.appendChild(sidebarFooterHost);

  const documentElement = new FakeElement("html", {
    right: 1200,
    width: 1200,
    height: 800,
  });
  documentElement.append(rail, sidebarRoot);
  const findById = (id) => {
    let result = null;
    const visit = (element) => {
      if (result) return;
      if (element.id === id) {
        result = element;
        return;
      }
      element.children.forEach(visit);
    };
    visit(documentElement);
    visit(document.body);
    return result;
  };
  const document = {
    body: new FakeElement("body"),
    documentElement,
    visibilityState: "visible",
    createElement: (tagName) => new FakeElement(tagName),
    getElementById: findById,
    querySelector: (selector) => {
      if (String(selector).includes("data-app-navigation-rail")) return rail;
      return document.querySelectorAll(selector)[0] || null;
    },
    querySelectorAll: (selector) => {
      if (selector === "nav") return [sidebarNavigation];
      return documentElement.querySelectorAll(selector);
    },
  };
  const windowListeners = new Map();
  const addWindowListener = (type, handler) => {
    const handlers = windowListeners.get(type) || [];
    handlers.push(handler);
    windowListeners.set(type, handlers);
  };
  const removeWindowListener = (type, handler) => {
    const handlers = windowListeners.get(type) || [];
    windowListeners.set(type, handlers.filter((candidate) => candidate !== handler));
  };
  const dispatchWindowEvent = (event) => {
    for (const handler of [...(windowListeners.get(event.type) || [])]) {
      handler(event);
    }
  };
  const todayResetAt = new Date();
  todayResetAt.setHours(23, 45, 0, 0);
  const tomorrowResetAt = new Date(todayResetAt);
  tomorrowResetAt.setDate(todayResetAt.getDate() + 1);
  const appServerCreditExpiresAt = Math.floor(Date.now() / 1000) + 6 * 3600;
  let accountUsageResult = {
    status: "ok",
    planType: "pro",
    fetchedAt: Math.floor(Date.now() / 1000),
    primary: {
      usedPercent: 15,
      windowMinutes: 300,
      resetsAt: Math.floor(todayResetAt.getTime() / 1000),
    },
    secondary: {
      usedPercent: 40,
      windowMinutes: 10080,
      resetsAt: Math.floor(tomorrowResetAt.getTime() / 1000),
    },
    credits: {
      hasCredits: true,
      unlimited: false,
      balance: "42",
    },
    resetCredits: {
      availableCount: 3,
      nextExpiresAt: Math.floor(tomorrowResetAt.getTime() / 1000),
    },
  };
  let accountUsageCalls = 0;
  let appServerUsageCalls = 0;
  let appServerUsageResult = {
    rateLimits: {
      limitId: "codex",
      primary: {
        usedPercent: 65,
        windowDurationMins: 10_080,
        resetsAt: Math.floor(tomorrowResetAt.getTime() / 1000),
      },
      planType: "free",
    },
    rateLimitsByLimitId: {
      codex: {
        limitId: "codex",
        primary: {
          usedPercent: 20,
          windowDurationMins: 10_080,
          resetsAt: Math.floor(tomorrowResetAt.getTime() / 1000),
        },
        credits: {
          hasCredits: true,
          unlimited: false,
          balance: "77",
        },
        planType: "plus",
      },
      codex_bengalfox: {
        limitId: "codex_bengalfox",
        primary: {
          usedPercent: 35,
          windowDurationMins: 300,
          resetsAt: Math.floor(todayResetAt.getTime() / 1000),
        },
      },
    },
  };
  const scheduledDelays = [];
  const window = {
    __codeyReadAccountRateLimits: async () => {
      appServerUsageCalls += 1;
      return appServerUsageResult;
    },
    __codeySessionToolsInjectLoaded: true,
    __codexSessionDeleteBridge: async (path, args) => {
      if (path === "/api/store_official_account_usage") {
        assert.equal(args.authGeneration, 1);
        assert.equal(args.snapshot.primary.usedPercent, 20);
        assert.equal(args.snapshot.resetCredits, undefined);
        assert.ok(args.snapshot.fetchedAt > 0);
        return { status: "ok" };
      }
      if (path === "/account/usage") {
        accountUsageCalls += 1;
        return accountUsageResult;
      }
      if (path === "/backend/status") return { status: "ok", availableUpdate: null };
      if (path === "/backend/health") return { status: "ok" };
      throw new Error(`unexpected bridge path: ${path}`);
    },
    addEventListener: addWindowListener,
    alert() {},
    clearTimeout() {},
    dispatchEvent: dispatchWindowEvent,
    getComputedStyle: () => ({ display: "flex", visibility: "visible" }),
    innerHeight: 800,
    innerWidth: 1200,
    localStorage: { getItem: () => null, key: () => null, length: 0, setItem() {} },
    removeEventListener: removeWindowListener,
    setTimeout: (_callback, delay) => {
      scheduledDelays.push(delay);
      return scheduledDelays.length;
    },
  };
  window.window = window;

  runRenderer({
    console,
    document,
    HTMLElement: FakeElement,
    location: { pathname: "/", search: "" },
    MutationObserver: class {
      disconnect() {}
      observe() {}
    },
    URLSearchParams,
    window,
  });

  await window.__codeyRefreshAccountUsage();

  const usage = findById("codey-account-usage");
  const settingsButton = findById("codey-settings-button");
  const injectedStyle = findById("codey-core-injected-style");
  assert.ok(usage);
  assert.ok(settingsButton);
  assert.ok(injectedStyle);
  const usageStyle = injectedStyle.textContent.match(/#codey-account-usage \{([^}]+)\}/)?.[1];
  assert.ok(usageStyle);
  assert.match(usageStyle, /\bborder: 0;/);
  assert.match(usageStyle, /--codey-usage-surface: light-dark\(#ffffff, #222226\);/);
  assert.match(usageStyle, /background: linear-gradient\(180deg, var\(--codey-usage-surface\) 0%, var\(--codey-usage-surface\) calc\(100% - 16px\), color-mix\(in srgb, var\(--codey-usage-surface\) 0%, transparent\) 100%\);/);
  assert.doesNotMatch(injectedStyle.textContent, /backdrop-filter/);
  assert.match(injectedStyle.textContent, /\.codey-usage-meter \{ display: block;[^}]*height: 3px;[^}]*max-height: 3px;/);
  assert.match(injectedStyle.textContent, /data-tone="normal"[^}]*--codey-usage-accent: light-dark\(/);
  assert.match(injectedStyle.textContent, /data-tone="warning"[^}]*--codey-usage-accent: light-dark\(/);
  assert.match(injectedStyle.textContent, /data-tone="critical"[^}]*--codey-usage-accent: light-dark\(/);
  assert.match(injectedStyle.textContent, /#codey-account-usage:hover \.codey-usage-details/);
  assert.match(injectedStyle.textContent, /\.codey-usage-details \{[^}]*border: 0;[^}]*background: light-dark\(#ffffff/);
  assert.match(injectedStyle.textContent, /\.codey-usage-detail-gauge \.codey-usage-meter \{ flex: 0 1 74%;/);
  assert.match(injectedStyle.textContent, /\.codey-usage-detail-percent \{[^}]*font-size: 19px;/);
  assert.doesNotMatch(injectedStyle.textContent, /#codey-account-usage\[data-codey-state="stale"\] \{[^}]*opacity:/);
  assert.match(injectedStyle.textContent, /\.codey-usage-plan-tag \{[^}]*border:[^}]*background: color-mix\(in srgb, #0a84ff 13%, transparent\);/);
  assert.equal(usage.parentElement, sidebarFooterHost);
  assert.equal(usage.nextElementSibling, nativeProfileFooter);
  assert.deepEqual(sidebarFooterHost.children, [usage, nativeProfileFooter]);
  assert.equal(sidebarFooterHost.getAttribute("data-codey-usage-host"), "true");
  assert.equal(rail.getAttribute("data-codey-usage-host"), null);
  assert.match(usage.innerHTML, /class="codey-usage-list"/);
  assert.match(usage.innerHTML, /每周<\/span>\s*<\/span>\s*<span class="codey-usage-value">60<span class="codey-usage-unit">%[\s\S]*?5 小时<\/span>\s*<\/span>\s*<span class="codey-usage-value">85</);
  assert.match(usage.innerHTML, /data-window="weekly" data-tone="normal"/);
  assert.match(usage.innerHTML, /data-window="five-hour" data-tone="healthy"/);
  assert.match(usage.innerHTML, /今天 \d{2}:\d{2} 重置/);
  assert.match(usage.innerHTML, /明天 \d{2}:\d{2} 重置/);
  const summaryHtml = usage.innerHTML.split('class="codey-usage-details"')[0];
  assert.match(summaryHtml, /class="codey-usage-plan-tag" data-pro-tier="200">Pro 200<\/span>\s*<span class="codey-usage-window-label">每周</);
  assert.doesNotMatch(summaryHtml, /剩余额度/);
  assert.match(summaryHtml, /class="codey-usage-reset">明天 \d{2}:\d{2}<\/span>/);
  assert.doesNotMatch(summaryHtml, /重置/);
  assert.doesNotMatch(summaryHtml, /余额|>42</);
  assert.doesNotMatch(summaryHtml, /codey-usage-meter/);
  assert.doesNotMatch(summaryHtml, /codey-usage-border-progress/);
  assert.match(usage.innerHTML, /class="codey-usage-details" role="tooltip"/);
  assert.match(usage.innerHTML, /5 小时额度[\s\S]*?今天 \d{2}:\d{2} 重置[\s\S]*?codey-usage-detail-percent">85%/);
  assert.match(usage.innerHTML, /周额度[\s\S]*?明天 \d{2}:\d{2} 重置[\s\S]*?codey-usage-detail-percent">60%/);
  assert.doesNotMatch(usage.innerHTML, /已用|detail-value">剩余/);
  assert.match(usage.innerHTML, /Credits 余额[\s\S]*?42/);
  assert.match(usage.innerHTML, /更新于 \d{2}:\d{2}/);
  assert.match(usage.innerHTML, /额度详情[\s\S]*?更新于 \d{2}:\d{2}/);
  assert.match(usage.innerHTML, /剩余重置次数[\s\S]*?3 次[\s\S]*?明天 \d{2}:\d{2} 过期/);
  assert.equal(usage.dataset.creditExpiring, undefined);
  assert.doesNotMatch(usage.innerHTML, /codey-usage-credit-dot/);
  assert.equal(usage.dataset.windowCount, "2");
  assert.equal(usage.dataset.plan, undefined);
  assert.equal(usage.getAttribute("tabindex"), "0");
  assert.equal(usage.getAttribute("aria-describedby"), "codey-account-usage-details");
  assert.match(usage.getAttribute("aria-label"), /周额度剩余 60%/);
  assert.match(usage.getAttribute("aria-label"), /5 小时额度剩余 85%/);

  const originalResetCredits = accountUsageResult.resetCredits;
  for (const [hours, expiring] of [[17, true], [19, false]]) {
    accountUsageResult.resetCredits = {
      availableCount: 3,
      nextExpiresAt: Math.floor(Date.now() / 1000) + hours * 3600,
    };
    await window.__codeyRefreshAccountUsage();
    assert.equal(usage.dataset.creditExpiring === "true", expiring);
    assert.equal(usage.innerHTML.includes("codey-usage-credit-dot"), expiring);
  }
  accountUsageResult.resetCredits = originalResetCredits;

  accountUsageResult = {
    ...accountUsageResult,
    primary: { ...accountUsageResult.primary, usedPercent: 65 },
    secondary: { ...accountUsageResult.secondary, usedPercent: 85 },
  };
  await window.__codeyRefreshAccountUsage();
  assert.match(usage.innerHTML, /data-window="weekly" data-tone="critical"[\s\S]*?15%/);
  assert.match(usage.innerHTML, /data-window="five-hour" data-tone="warning"[\s\S]*?35%/);

  accountUsageResult = {
    ...accountUsageResult,
    primary: {
      ...accountUsageResult.secondary,
      resetsAt: Math.floor(new Date(2030, 10, 11, 15, 3).getTime() / 1000),
    },
    secondary: null,
    credits: { hasCredits: false, unlimited: false, balance: "0" },
    resetCredits: { availableCount: 0, nextExpiresAt: Math.floor(Date.now() / 1000) + 3600 },
  };
  await window.__codeyRefreshAccountUsage();
  assert.equal(usage.dataset.windowCount, "1");
  assert.match(usage.innerHTML, /周额度/);
  assert.doesNotMatch(usage.innerHTML, /data-window="five-hour"/);
  assert.doesNotMatch(usage.innerHTML, /Credits 余额|剩余重置次数|codey-usage-credit-dot/);
  assert.equal(usage.dataset.creditExpiring, undefined);
  assert.match(usage.innerHTML, /class="codey-usage-reset">11月11日 15:03 重置<\/span>/);
  assert.doesNotMatch(usage.innerHTML, /codey-usage-border-progress/);
  const singleWeeklySummary = usage.innerHTML.split('class="codey-usage-details"')[0];
  assert.match(singleWeeklySummary, /style="--codey-usage-remaining:0\.15"/);
  assert.match(singleWeeklySummary, /class="codey-usage-meter" aria-hidden="true"><span><\/span><\/span>/);

  accountUsageResult = { status: "error", message: "官方额度接口返回 401", authGeneration: 1 };
  appServerUsageResult.rateLimitsByLimitId.codex.primary.resetsAt =
    Math.floor(Date.now() / 1000) + 29.5 * 60 * 60;
  await window.__codeyRefreshAccountUsage();
  assert.equal(appServerUsageCalls, 1);
  assert.equal(usage.dataset.windowCount, "1");
  assert.match(usage.innerHTML, /周额度[\s\S]*?80%/);
  assert.doesNotMatch(usage.innerHTML, /data-window="five-hour"/);
  assert.doesNotMatch(usage.getAttribute("aria-label"), /5 小时额度/);
  assert.match(usage.getAttribute("aria-label"), /1 天 5 小时后重置/);
  assert.match(usage.innerHTML, /Credits 余额[\s\S]*?77/);
  assert.doesNotMatch(usage.innerHTML, /剩余重置次数|codey-usage-credit-dot/);
  assert.equal(usage.dataset.creditExpiring, undefined);
  assert.match(usage.innerHTML, /class="codey-usage-plan-tag" data-plan="plus">Plus<\/span>/);

  accountUsageResult = { status: "unavailable", reason: "third_party" };
  const refreshSchedulesBeforeUnavailable = scheduledDelays.filter(
    (delay) => delay === 60_000,
  ).length;
  await window.__codeyRefreshAccountUsage();
  assert.equal(findById("codey-account-usage"), null);
  assert.equal(sidebarFooterHost.getAttribute("data-codey-usage-host"), null);
  assert.equal(rail.getAttribute("data-codey-usage-host"), null);
  assert.equal(
    scheduledDelays.filter((delay) => delay === 60_000).length,
    refreshSchedulesBeforeUnavailable,
  );

  accountUsageResult = {
    status: "ok",
    planType: "plus",
    primary: {
      usedPercent: 20,
      windowMinutes: 10080,
      resetsAt: Math.floor(tomorrowResetAt.getTime() / 1000),
    },
  };
  await window.__codeyRefreshAccountUsage();
  const remountedUsage = findById("codey-account-usage");
  assert.ok(remountedUsage);
  assert.equal(accountUsageCalls, 8);
  assert.equal(appServerUsageCalls, 1);
  assert.equal(remountedUsage.parentElement, sidebarFooterHost);
  assert.equal(remountedUsage.nextElementSibling, nativeProfileFooter);
  assert.match(remountedUsage.innerHTML, /周额度/);
  const remountedSummaryHtml = remountedUsage.innerHTML.split('class="codey-usage-details"')[0];
  assert.doesNotMatch(remountedSummaryHtml, /data-window="five-hour"/);
  assert.match(remountedSummaryHtml, /class="codey-usage-plan-tag" data-plan="plus">Plus<\/span>/);
  assert.match(remountedSummaryHtml, /class="codey-usage-reset">\d+月\d+日 \d{2}:\d{2} 重置<\/span>/);
  assert.doesNotMatch(remountedSummaryHtml, /今天|明天/);

  for (const [planType, expectedLabel, expectedTier] of [
    ["prolite", "Pro 100", "100"],
    ["pro", "Pro 200", "200"],
    ["promax", "Pro 500", "500"],
    ["  ProLite  ", "Pro 100", "100"],
    ["pro100", "Pro 100", "100"],
    ["pro200", "Pro 200", "200"],
    ["pro500", "Pro 500", "500"],
    ["pro 100", "Pro 100", "100"],
    ["pro_200", "Pro 200", "200"],
    ["pro-500", "Pro 500", "500"],
    ["Pro $100", "Pro 100", "100"],
    ["5x", "Pro 5x"],
    ["pro5x", "Pro 5x"],
    ["pro20x", "Pro 20x"],
    ["plus", "Plus"],
    ["free", "Free"],
    ["business_prolite", "business_prolite"],
    ["business_pro100", "business_pro100"],
    ["pro500_trial", "pro500_trial"],
    ["pro_lite", "pro_lite"],
    ["business_plus", "business_plus"],
    ["  future_plan  ", "future_plan"],
    ["__proto__", "__proto__"],
    ['pro500" data-pro-tier="500', 'pro500" data-pro-tier="500'],
  ]) {
    accountUsageResult = { ...accountUsageResult, planType };
    await window.__codeyRefreshAccountUsage();
    assert.equal(
      remountedUsage.innerHTML.match(/class="codey-usage-plan-tag"(?: data-plan="plus")?(?: data-pro-tier="(?:100|200|500)")?>([^<]*)<\/span>/)?.[1],
      expectedLabel.replaceAll('"', "&quot;"),
      `rendered plan label for ${planType}`,
    );
    assert.equal(
      remountedUsage.innerHTML.match(/class="codey-usage-plan-tag" data-pro-tier="([^"]*)"/)?.[1],
      expectedTier,
      `rendered Pro tier for ${planType}`,
    );
    assert.equal(
      remountedUsage.innerHTML.includes('data-plan="plus"'),
      expectedLabel === "Plus",
      `applies Plus styling only to Plus for ${planType}`,
    );
    assert.equal(findById("codey-account-usage"), remountedUsage);
  }

  for (const [remaining, tone] of [[100, "healthy"], [71, "healthy"], [70, "normal"], [57, "normal"], [40, "warning"], [20, "critical"], [0, "critical"]]) {
    accountUsageResult = {
      ...accountUsageResult,
      primary: { ...accountUsageResult.primary, usedPercent: 100 - remaining },
    };
    await window.__codeyRefreshAccountUsage();
    const summary = remountedUsage.innerHTML.split('class="codey-usage-details"')[0];
    assert.ok(summary.includes(`data-window="weekly" data-tone="${tone}"`));
    assert.ok(summary.includes(`style="--codey-usage-remaining:${remaining / 100}"`));
    assert.ok(summary.includes('class="codey-usage-meter" aria-hidden="true"><span></span></span>'));
    assert.doesNotMatch(summary, /codey-usage-border-progress/);
  }

  accountUsageResult = {
    ...accountUsageResult,
    secondary: { usedPercent: 64, windowMinutes: 300, resetsAt: Math.floor(todayResetAt.getTime() / 1000) },
  };
  await window.__codeyRefreshAccountUsage();
  assert.equal(remountedUsage.dataset.windowCount, "2");
  assert.doesNotMatch(remountedUsage.innerHTML.split('class="codey-usage-details"')[0], /codey-usage-meter/);

  accountUsageResult = { ...accountUsageResult, primary: null };
  await window.__codeyRefreshAccountUsage();
  assert.equal(remountedUsage.dataset.windowCount, "1");
  assert.doesNotMatch(remountedUsage.innerHTML.split('class="codey-usage-details"')[0], /codey-usage-meter/);
  assert.match(remountedUsage.innerHTML, /data-window="five-hour"/);

  accountUsageResult = { status: "disabled" };
  await window.__codeyRefreshAccountUsage();
  assert.equal(findById("codey-account-usage"), null);
});

const createStartupUpdateFixture = (bridge) => {
  const rail = new FakeElement("nav", { right: 52, width: 52, height: 846, top: 44 });
  rail.setAttribute("data-app-navigation-rail", "true");
  const cluster = new FakeElement("div", { right: 44, width: 36, height: 36, top: 850 });
  const stack = new FakeElement("div", { right: 44, width: 36, height: 36, top: 850 });
  const profileSlot = new FakeElement("span", { right: 44, width: 36, height: 36, top: 850 });
  const profile = new FakeElement("button", { right: 44, width: 36, height: 36, top: 850 });
  profile.setAttribute("aria-label", "打开个人资料菜单");
  profileSlot.appendChild(profile);
  stack.appendChild(profileSlot);
  cluster.appendChild(stack);
  rail.appendChild(cluster);
  const documentElement = new FakeElement("html");
  documentElement.appendChild(rail);
  const elementsById = new Map();
  let nextTimerId = 1;
  let clock = Date.now();
  const timers = [];
  const events = [];
  const alerts = [];
  const documentListeners = new Map();
  const windowListeners = new Map();
  const activeTimers = () => timers.filter((timer) => !timer.cleared);
  const visibleButton = () =>
    elementsById.get("codey-settings-button") || null;
  // 注入可控时钟：健康检查用排程间隔判断页面是否刚从系统睡眠中恢复。
  class FixtureDate extends Date {
    constructor(...args) {
      super(...(args.length > 0 ? args : [clock]));
    }

    static now() {
      return clock;
    }
  }
  const document = {
    body: new FakeElement("body"),
    documentElement,
    visibilityState: "visible",
    addEventListener(type, handler) {
      const handlers = documentListeners.get(type) || [];
      handlers.push(handler);
      documentListeners.set(type, handlers);
    },
    createElement: (tagName) => {
      const element = new FakeElement(tagName);
      let id = element.id;
      Object.defineProperty(element, "id", {
        configurable: true,
        get: () => id,
        set: (value) => {
          id = String(value);
          if (id) elementsById.set(id, element);
        },
      });
      const originalSetAttribute = element.setAttribute.bind(element);
      element.setAttribute = (name, value) => {
        originalSetAttribute(name, value);
        if (name === "id") elementsById.set(String(value), element);
      };
      return element;
    },
    getElementById: (id) => {
      const element = id === "codey-settings-button"
        ? visibleButton()
        : elementsById.get(id);
      return element?.isConnected ? element : null;
    },
    querySelector: (selector) =>
      String(selector).includes("data-app-navigation-rail") && rail.isConnected
        ? rail
        : null,
    querySelectorAll: () => [],
  };
  const window = {
    __codexSessionDeleteBridge: async (path, payload, options) => {
      if (path === "/internal/codey/session-tools/load") {
        window.__codeySessionToolsInjectLoaded = true;
        return { status: "ok" };
      }
      return bridge(path, payload, options);
    },
    addEventListener(type, handler) {
      const handlers = windowListeners.get(type) || [];
      handlers.push(handler);
      windowListeners.set(type, handlers);
    },
    alert(message) {
      alerts.push(String(message));
    },
    clearTimeout(id) {
      const timer = timers.find((entry) => entry.id === id);
      if (timer) timer.cleared = true;
    },
    dispatchEvent(event) {
      events.push(event);
      for (const handler of windowListeners.get(event.type) || []) handler(event);
      return true;
    },
    getComputedStyle: () => ({ display: "flex", visibility: "visible" }),
    innerWidth: 1200,
    localStorage: { getItem: () => null, key: () => null, length: 0, setItem() {} },
    requestIdleCallback(callback, options = {}) {
      const timer = {
        id: nextTimerId,
        callback,
        delay: options.timeout ?? 0,
        cleared: false,
        idle: true,
      };
      nextTimerId += 1;
      timers.push(timer);
      return timer.id;
    },
    setTimeout(callback, delay) {
      const timer = { id: nextTimerId, callback, delay, cleared: false };
      nextTimerId += 1;
      timers.push(timer);
      return timer.id;
    },
  };
  window.window = window;

  runRenderer({
    console,
    CustomEvent: class {
      constructor(type, init = {}) {
        this.type = type;
        this.detail = init.detail;
      }
    },
    Date: FixtureDate,
    document,
    HTMLElement: FakeElement,
    location: { pathname: "/", search: "" },
    MutationObserver: class {
      disconnect() {}
      observe() {}
    },
    URLSearchParams,
    window,
  });

  return {
    activeTimers,
    advanceClock(milliseconds) {
      clock += milliseconds;
    },
    alerts,
    document,
    dispatchDocumentEvent(type) {
      for (const handler of documentListeners.get(type) || []) {
        handler({ type });
      }
    },
    elementsById,
    events,
    timers,
    window,
  };
};

test("hydrates the passive update badge from startup backend state", async () => {
  const bridgeCalls = [];
  const fixture = createStartupUpdateFixture(async (path, payload) => {
    bridgeCalls.push({ path, payload });
    if (path === "/backend/status") {
      return {
        status: "ok",
        availableUpdate: {
          currentVersion: "0.3.9",
          latestVersion: "0.4.0",
          updateAvailable: true,
          selectedAsset: { fileName: "Codey-0.4.0.zip" },
        },
      };
    }
    if (path === "/backend/health") return { status: "ok" };
    throw new Error(`unexpected bridge path: ${path}`);
  });

  await new Promise((resolve) => setImmediate(resolve));

  const button = fixture.document.getElementById("codey-settings-button");
  assert.ok(button);
  assert.equal(button.getAttribute("data-codey-update-available"), "true");
  assert.equal(button.getAttribute("aria-label"), "打开 Codey 配置，有可用更新");
  assert.equal(fixture.window.__codeyUpdateAvailability.latestVersion, "0.4.0");
  const updateEvents = fixture.events.filter(
    (event) => event.type === "codey-update-availability-changed",
  );
  assert.equal(updateEvents.length, 1);
  assert.equal(fixture.document.getElementById("codey-update-check-status"), null);
  assert.equal(fixture.document.getElementById("codey-update-dialog"), null);
  assert.equal(
    fixture.activeTimers().some((timer) => timer.delay === 30 * 60 * 1000),
    false,
  );
  assert.deepEqual(
    bridgeCalls.map(({ path }) => path),
    ["/backend/status", "/backend/health"],
  );
  assert.equal(
    fixture.activeTimers().some((timer) => timer.delay === 30_000),
    true,
  );

  let unchangedAttributeWrites = 0;
  const originalSetAttribute = button.setAttribute.bind(button);
  button.setAttribute = (...args) => {
    unchangedAttributeWrites += 1;
    originalSetAttribute(...args);
  };
  await fixture.window.__codeyRefreshRuntimeHealth();
  assert.equal(unchangedAttributeWrites, 0);
});

test("falls back to a passive periodic check when backend update state hangs", async () => {
  const fixture = createStartupUpdateFixture(
    async () => new Promise(() => {}),
  );

  const timeoutTimer = fixture.activeTimers().find(
    (timer) => timer.delay === 10_000,
  );
  assert.ok(timeoutTimer);
  timeoutTimer.cleared = true;
  timeoutTimer.callback();
  await new Promise((resolve) => setImmediate(resolve));

  assert.equal(fixture.document.getElementById("codey-update-check-status"), null);
  assert.equal(fixture.document.getElementById("codey-update-dialog"), null);
  assert.equal(fixture.window.__codeyUpdateAvailability, null);
  assert.equal(
    fixture.activeTimers().some((timer) => timer.delay === 30 * 60 * 1000),
    true,
  );
});

test("saved update policy controls renderer polling and rejects badges when off", async () => {
  const calls = [];
  const fixture = createStartupUpdateFixture(async (path) => {
    calls.push(path);
    if (path === "/backend/status") return { codeyUpdatePolicy: "off" };
    if (path === "/backend/health") return { status: "ok" };
    if (path === "/account/usage") return { status: "disabled" };
    if (path === "/api/check_for_updates") return { updateAvailable: false };
    throw new Error(`unexpected bridge path: ${path}`);
  });
  await new Promise((resolve) => setImmediate(resolve));
  const updateTimers = () => fixture.activeTimers().filter((timer) => timer.delay === 30 * 60 * 1000);
  assert.equal(updateTimers().length, 0);
  assert.equal(calls.includes("/api/check_for_updates"), false);

  fixture.window.dispatchEvent({ type: "codey:config-changed", detail: { config: { codeyUpdatePolicy: "stable" } } });
  for (const timer of fixture.activeTimers().filter((timer) => timer.delay === 0)) {
    timer.cleared = true;
    timer.callback();
  }
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(calls.filter((path) => path === "/api/check_for_updates").length, 1);
  assert.equal(updateTimers().length, 1);

  fixture.window.dispatchEvent({ type: "codey:config-changed", detail: { config: { codeyUpdatePolicy: "off" } } });
  assert.equal(updateTimers().length, 0);
  fixture.window.dispatchEvent({ type: "codey:config-changed" });
  assert.equal(updateTimers().length, 0);
  fixture.window.dispatchEvent({ type: "codey-update-availability-changed", detail: { updateAvailable: true, latestVersion: "2.0.0" } });
  assert.equal(fixture.document.getElementById("codey-settings-button").getAttribute("data-codey-update-available"), null);
});

test("disabling renderer automatic checks ignores an in-flight update response", async () => {
  let resolveUpdate;
  const fixture = createStartupUpdateFixture(async (path) => {
    if (path === "/backend/status") return { codeyUpdatePolicy: "stable" };
    if (path === "/backend/health") return { status: "ok" };
    if (path === "/api/check_for_updates") return new Promise((resolve) => { resolveUpdate = resolve; });
    throw new Error(`unexpected bridge path: ${path}`);
  });
  await new Promise((resolve) => setImmediate(resolve));
  const timer = fixture.activeTimers().find((entry) => entry.delay === 0);
  assert.ok(timer);
  timer.cleared = true;
  timer.callback();
  assert.equal(typeof resolveUpdate, "function");
  fixture.window.dispatchEvent({ type: "codey:config-changed", detail: { config: { codeyUpdatePolicy: "off" } } });
  resolveUpdate({ updateAvailable: true, latestVersion: "2.0.0" });
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(fixture.window.__codeyUpdateAvailability, null);
  assert.equal(fixture.activeTimers().some((entry) => entry.delay === 30 * 60 * 1000), false);
});

test("triggers an immediate update check when startup status has no cached update yet", async () => {
  const calls = [];
  const fixture = createStartupUpdateFixture(async (path) => {
    calls.push(path);
    if (path === "/backend/status") {
      return { status: "ok", codeyUpdatePolicy: "stable", availableUpdate: null };
    }
    if (path === "/backend/health") return { status: "ok" };
    if (path === "/api/check_for_updates") {
      return {
        status: "ok",
        currentVersion: "1.6.11",
        latestVersion: "1.6.12",
        updateAvailable: true,
        selectedAsset: { fileName: "Codey-1.6.12.zip" },
      };
    }
    throw new Error(`unexpected bridge path: ${path}`);
  });

  await new Promise((resolve) => setImmediate(resolve));
  const initialTimer = fixture.activeTimers().find((entry) => entry.delay === 0);
  assert.ok(initialTimer);
  assert.equal(fixture.activeTimers().some((entry) => entry.delay === 30 * 60 * 1000), false);

  initialTimer.cleared = true;
  initialTimer.callback();
  await new Promise((resolve) => setImmediate(resolve));

  const button = fixture.document.getElementById("codey-settings-button");
  assert.equal(calls.filter((path) => path === "/api/check_for_updates").length, 1);
  assert.equal(button.getAttribute("data-codey-update-available"), "true");
  assert.equal(fixture.window.__codeyUpdateAvailability?.latestVersion, "1.6.12");
  assert.equal(fixture.activeTimers().some((entry) => entry.delay === 30 * 60 * 1000), false);
});

test("marks the Codey icon unavailable after consecutive hung health checks and recovers", async () => {
  let healthMode = "hang";
  const fixture = createStartupUpdateFixture(async (path) => {
    if (path === "/backend/status") {
      return { status: "ok", availableUpdate: null };
    }
    if (path === "/backend/health") {
      return healthMode === "healthy"
        ? { status: "ok" }
        : new Promise(() => {});
    }
    throw new Error(`unexpected bridge path: ${path}`);
  });

  const fireLatestHealthTimeout = () => {
    const timer = fixture.activeTimers()
      .filter((candidate) => candidate.delay === 3_250)
      .at(-1);
    assert.ok(timer, "health timeout should be armed");
    timer.cleared = true;
    timer.callback();
  };

  fireLatestHealthTimeout();
  await new Promise((resolve) => setImmediate(resolve));

  const button = fixture.document.getElementById("codey-settings-button");
  assert.ok(button);
  assert.equal(button.getAttribute("data-codey-runtime-state"), "checking");

  const retryTimer = fixture.activeTimers().find(
    (candidate) => candidate.delay === 1_000,
  );
  assert.ok(retryTimer, "first health failure should retry after one second");
  retryTimer.cleared = true;
  retryTimer.callback();
  fireLatestHealthTimeout();
  await new Promise((resolve) => setImmediate(resolve));

  assert.equal(button.getAttribute("data-codey-runtime-state"), "unavailable");
  assert.match(button.getAttribute("aria-label"), /Codey 连接中断/);
  assert.match(button.title, /Codey 后端未响应/);
  assert.ok(
    fixture.activeTimers().some((candidate) => candidate.delay === 5_000),
    "an unavailable backend should be rechecked quickly",
  );
  button.dispatchEvent({
    type: "click",
    preventDefault() {},
    stopPropagation() {},
  });
  // 点击先当场复查，复查仍超时才提示。
  assert.deepEqual(fixture.alerts, []);
  fireLatestHealthTimeout();
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(fixture.alerts, [
    "Codey 与 Codex 的连接已中断，当前配置面板无法连接。"
    + "Codey 会继续尝试自动恢复；若长时间仍未恢复，请退出 Codex 后重新启动 Codey。",
  ]);

  healthMode = "healthy";
  await fixture.window.__codeyRefreshRuntimeHealth();

  assert.equal(button.getAttribute("data-codey-runtime-state"), "healthy");
  assert.equal(button.getAttribute("aria-label"), "打开 Codey 配置");
  assert.equal(button.title, "打开 Codey 配置");
  assert.equal(fixture.window.__codeyRuntimeHealth.consecutiveFailures, 0);
});

test("opens settings instead of warning when a stale unavailable state has recovered", async () => {
  let healthy = false;
  const fixture = createStartupUpdateFixture(async (path) => {
    if (path === "/backend/status") return { status: "ok", availableUpdate: null };
    if (path === "/backend/health") {
      return healthy ? { status: "ok" } : { status: "failed", code: "bridge_unavailable" };
    }
    throw new Error(`unexpected bridge path: ${path}`);
  });
  await new Promise((resolve) => setImmediate(resolve));
  const button = fixture.document.getElementById("codey-settings-button");
  assert.equal(button.getAttribute("data-codey-runtime-state"), "unavailable");

  let toggles = 0;
  fixture.window.__codeySettingsOverlay = { toggle: () => { toggles += 1; } };
  healthy = true;
  button.dispatchEvent({ type: "click", preventDefault() {}, stopPropagation() {} });
  await new Promise((resolve) => setImmediate(resolve));

  assert.deepEqual(fixture.alerts, []);
  assert.equal(toggles, 1);
  assert.equal(button.getAttribute("data-codey-runtime-state"), "healthy");
});

test("does not count bridge rebuilds or renderer stalls as backend failures", async () => {
  let healthResult = { status: "failed", code: "bridge_reinstalled" };
  const fixture = createStartupUpdateFixture(async (path) => {
    if (path === "/backend/status") return { status: "ok", availableUpdate: null };
    if (path === "/backend/health") return healthResult;
    throw new Error(`unexpected bridge path: ${path}`);
  });
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(fixture.window.__codeyRuntimeHealth?.consecutiveFailures ?? 0, 0);

  // 主线程卡住时超时回调远晚于预算才触发，同样不能据此判定后端中断。
  for (let attempt = 0; attempt < 3; attempt += 1) {
    healthResult = new Promise(() => {});
    const check = fixture.window.__codeyRefreshRuntimeHealth();
    fixture.advanceClock(10_000);
    const timeout = fixture.activeTimers().filter((timer) => timer.delay === 3_250).at(-1);
    timeout.cleared = true;
    timeout.callback();
    await check;
  }
  const button = fixture.document.getElementById("codey-settings-button");
  assert.notEqual(button.getAttribute("data-codey-runtime-state"), "unavailable");
  assert.equal(fixture.window.__codeyRuntimeHealth?.consecutiveFailures ?? 0, 0);
});

test("pauses Codey health checks while the page is hidden and resumes immediately", async () => {
  let healthCalls = 0;
  const fixture = createStartupUpdateFixture(async (path) => {
    if (path === "/backend/status") return { status: "ok", availableUpdate: null };
    if (path === "/backend/health") {
      healthCalls += 1;
      return { status: "ok" };
    }
    throw new Error(`unexpected bridge path: ${path}`);
  });
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(healthCalls, 1);

  fixture.document.visibilityState = "hidden";
  fixture.dispatchDocumentEvent("visibilitychange");
  assert.equal(
    fixture.activeTimers().some((timer) => timer.delay === 30_000),
    false,
  );
  await fixture.window.__codeyRefreshRuntimeHealth();
  assert.equal(healthCalls, 1);

  const timersBeforeVisible = new Set(fixture.activeTimers());
  fixture.document.visibilityState = "visible";
  fixture.dispatchDocumentEvent("visibilitychange");
  const immediateTimer = fixture.activeTimers().find(
    (timer) => timer.delay === 0 && !timersBeforeVisible.has(timer),
  );
  assert.ok(immediateTimer);
  immediateTimer.cleared = true;
  immediateTimer.callback();
  await new Promise((resolve) => setImmediate(resolve));

  assert.equal(healthCalls, 2);
  assert.equal(
    fixture.activeTimers().some((timer) => timer.delay === 30_000),
    true,
  );
});

test("widens the health check budget right after the machine resumes from sleep", async () => {
  const fixture = createStartupUpdateFixture(async (path) => {
    if (path === "/backend/status") return { status: "ok", availableUpdate: null };
    if (path === "/account/usage") return { status: "disabled" };
    if (path === "/backend/health") return new Promise(() => {});
    throw new Error(`unexpected bridge path: ${path}`);
  });
  await new Promise((resolve) => setImmediate(resolve));

  const fireLatestTimer = (delay) => {
    const timer = fixture.activeTimers()
      .filter((entry) => entry.delay === delay)
      .at(-1);
    assert.ok(timer, `expected an armed ${delay}ms timer`);
    timer.cleared = true;
    timer.callback();
  };
  // 可见性恢复会同时排程健康检查和额度检查，两者都是 0 延迟。
  const fireImmediateTimers = () => {
    for (const timer of fixture.activeTimers().filter((entry) => entry.delay === 0)) {
      timer.cleared = true;
      timer.callback();
    }
  };

  // 常规状态下沿用原预算。
  assert.ok(fixture.activeTimers().some((entry) => entry.delay === 3_250));
  fireLatestTimer(3_250);
  await new Promise((resolve) => setImmediate(resolve));

  // 合盖休眠：页面隐藏期间不排程，唤醒后由可见性恢复路径立即重新检查。
  fixture.document.visibilityState = "hidden";
  fixture.dispatchDocumentEvent("visibilitychange");
  fixture.advanceClock(8 * 60 * 60 * 1000);
  fixture.document.visibilityState = "visible";
  fixture.dispatchDocumentEvent("visibilitychange");
  fireImmediateTimers();
  await new Promise((resolve) => setImmediate(resolve));

  // 唤醒瞬间后端同样刚被拉起，检查改用加宽的往返预算。
  assert.ok(
    fixture.activeTimers().some((entry) => entry.delay === 8_250),
    "恢复宽限期内应使用加宽的往返预算",
  );
  assert.equal(
    fixture.activeTimers().some((entry) => entry.delay === 3_250),
    false,
  );

  // 宽限期内保留更多失败次数：系统仍在恢复时不能凭三次超时判定后端退出。
  const button = fixture.document.getElementById("codey-settings-button");
  assert.ok(button);
  for (let attempt = 0; attempt < 3; attempt += 1) {
    fireLatestTimer(8_250);
    await new Promise((resolve) => setImmediate(resolve));
    fireLatestTimer(1_000);
    await new Promise((resolve) => setImmediate(resolve));
  }
  assert.equal(button.getAttribute("data-codey-runtime-state"), "checking");
});

test("repeated scans fast-path an already mounted rail button without layout reads", () => {
  const rail = new FakeElement("nav", { right: 52, width: 52, height: 846, top: 44 });
  rail.setAttribute("data-app-navigation-rail", "true");
  const cluster = new FakeElement("div", { right: 44, width: 36, height: 80, top: 806 });
  const stack = new FakeElement("div", { right: 44, width: 36, height: 80, top: 806 });
  const profileSlot = new FakeElement("span", { right: 44, width: 36, height: 36, top: 850 });
  const profile = new FakeElement("button", { right: 44, width: 36, height: 36, top: 850 });
  profile.setAttribute("aria-label", "打开个人资料菜单");
  profileSlot.appendChild(profile);
  stack.appendChild(profileSlot);
  cluster.appendChild(stack);
  rail.appendChild(cluster);
  const documentElement = new FakeElement("html");
  documentElement.appendChild(rail);

  let railQueries = 0;
  const document = {
    body: new FakeElement("body"),
    documentElement,
    createElement: (tagName) => new FakeElement(tagName),
    getElementById: (id) => documentElement.querySelector(`#${id}`),
    querySelector: (selector) => {
      if (String(selector).includes("data-app-navigation-rail")) {
        railQueries += 1;
        return rail.isConnected ? rail : null;
      }
      return null;
    },
    querySelectorAll: () => [],
  };
  const window = {
    addEventListener() {},
    alert() {},
    clearTimeout() {},
    getComputedStyle: () => ({ display: "flex", visibility: "visible" }),
    setTimeout: () => 1,
  };
  window.window = window;

  runRenderer({
    console,
    document,
    HTMLElement: FakeElement,
    location: { pathname: "/", search: "" },
    MutationObserver: class {
      observe() {}
      disconnect() {}
    },
    URLSearchParams,
    window,
  });

  const codeyButton = document.getElementById("codey-settings-button");
  assert.ok(codeyButton);
  assert.equal(codeyButton.parentElement, stack);
  railQueries = 0;
  for (const element of [rail, cluster, stack, profileSlot, profile, codeyButton]) {
    element.rectReads = 0;
  }
  for (let scan = 0; scan < 10; scan += 1) {
    window.__codeyRendererScan();
  }
  assert.equal(railQueries, 0);
  assert.equal(rail.rectReads, 0);
  assert.equal(stack.rectReads, 0);
  assert.equal(profile.rectReads, 0);
  assert.equal(codeyButton.rectReads, 0);
  assert.deepEqual(stack.children, [codeyButton, profileSlot]);

  const helpSlot = new FakeElement("span", { right: 44, width: 36, height: 36, top: 806 });
  const help = new FakeElement("button", { right: 44, width: 36, height: 36, top: 806 });
  help.setAttribute("aria-label", "帮助菜单");
  helpSlot.appendChild(help);
  stack.insertBefore(helpSlot, profileSlot);
  window.__codeyRendererInvalidateHeaderMount();
  window.__codeyRendererScan();

  assert.ok(railQueries > 0);
  assert.equal(codeyButton.__codeyRailAnchor, helpSlot);
  assert.equal(codeyButton.dataset.codeyRailSlot, "true");
  assert.deepEqual(stack.children, [codeyButton, helpSlot, profileSlot]);
});

test("mounts usage into the sidebar footer container Codex renders itself", async () => {
  const visibleHeader = new FakeElement("header", { right: 1200 });
  const sidebarRoot = new FakeElement("div", { right: 320, width: 320, height: 800 });
  sidebarRoot.setAttribute("data-sidebar-navigation-root", "");
  const sidebarContents = new FakeElement("div", { right: 320, width: 320, height: 800 });
  const sidebarNavigation = new FakeElement("nav", { right: 320, width: 320, height: 720 });
  const sidebarScroll = new FakeElement("div", { right: 320, width: 320, height: 620 });
  sidebarScroll.setAttribute("data-app-action-sidebar-scroll", "");
  sidebarNavigation.appendChild(sidebarScroll);
  const footerSlot = new FakeElement("div", { right: 320, width: 320, height: 0, top: 800 });
  footerSlot.setAttribute("class", "shrink-0");
  const codexFooterContent = new FakeElement("div", { right: 320, width: 320, height: 0, top: 800 });
  footerSlot.appendChild(codexFooterContent);
  sidebarContents.append(sidebarNavigation, footerSlot);
  sidebarRoot.appendChild(sidebarContents);

  const documentElement = new FakeElement("html", { right: 1200, width: 1200, height: 800 });
  documentElement.appendChild(sidebarRoot);
  const findById = (id) => {
    let result = null;
    const visit = (element) => {
      if (result) return;
      if (element.id === id) {
        result = element;
        return;
      }
      element.children.forEach(visit);
    };
    visit(documentElement);
    visit(document.body);
    visit(visibleHeader);
    return result;
  };
  const document = {
    body: new FakeElement("body"),
    documentElement,
    visibilityState: "visible",
    createElement: (tagName) => new FakeElement(tagName),
    getElementById: findById,
    querySelector: (selector) => document.querySelectorAll(selector)[0] || null,
    querySelectorAll: (selector) => {
      if (selector === "header") return [visibleHeader];
      if (selector === "nav") return [sidebarNavigation];
      return documentElement.querySelectorAll(selector);
    },
  };
  const resetsAt = Math.floor(Date.now() / 1000) + 3600;
  const usageSnapshot = {
    status: "ok",
    planType: "plus",
    fetchedAt: Math.floor(Date.now() / 1000),
    primary: { usedPercent: 20, windowMinutes: 300, resetsAt },
    secondary: { usedPercent: 45, windowMinutes: 10080, resetsAt },
  };
  const window = {
    __codeySessionToolsInjectLoaded: true,
    __codexSessionDeleteBridge: async (path) => {
      if (path === "/api/query_official_account_usage") return usageSnapshot;
      if (path === "/account/usage") return usageSnapshot;
      if (path === "/api/store_official_account_usage") return { status: "ok" };
      if (path === "/backend/status") return { status: "ok", availableUpdate: null };
      if (path === "/backend/health") return { status: "ok" };
      throw new Error(`unexpected bridge path: ${path}`);
    },
    addEventListener() {},
    alert() {},
    clearTimeout() {},
    dispatchEvent() {},
    getComputedStyle: (element) => ({
      display: element.visible ? "flex" : "none",
      flexShrink: element === footerSlot ? "0" : "1",
      position: "static",
      visibility: element.visible ? "visible" : "hidden",
      bottom: "auto",
    }),
    innerHeight: 800,
    innerWidth: 1200,
    localStorage: { getItem: () => null, key: () => null, length: 0, setItem() {} },
    setTimeout: () => 1,
  };
  window.window = window;

  runRenderer({
    console,
    document,
    HTMLElement: FakeElement,
    location: { pathname: "/", search: "" },
    MutationObserver: class {
      disconnect() {}
      observe() {}
    },
    URLSearchParams,
    window,
  });

  await window.__codeyRefreshAccountUsage();

  const usage = findById("codey-account-usage");
  assert.ok(usage, "the quota block mounts even when the footer holds no controls yet");
  assert.equal(usage.parentElement, footerSlot);
  assert.equal(usage.nextElementSibling, codexFooterContent);
  assert.equal(footerSlot.getAttribute("data-codey-usage-host"), "true");
  assert.equal(sidebarRoot.getAttribute("data-codey-usage-host"), null);
  assert.match(usage.innerHTML, /周额度/);
  assert.match(usage.innerHTML, /data-window="five-hour"/);
});

test("MCP reload bootstrap talks to the patched App Server client", async () => {
  const requests = [];
  const window = {
    __codeyRendererCoreLoaded: true,
    __codeyAppServerRequestClients: new Map([
      ["local", {
        sendRequest(...args) {
          requests.push(args);
          return {};
        },
      }],
    ]),
    addEventListener() {},
  };
  window.window = window;
  runRenderer({
    console,
    document: {
      documentElement: new FakeElement("html"),
      body: new FakeElement("body"),
      addEventListener() {},
      createElement: (tag) => new FakeElement(tag),
      getElementById: () => null,
      querySelector: () => null,
      querySelectorAll: () => [],
    },
    HTMLElement: FakeElement,
    location: { pathname: "/", search: "" },
    MutationObserver: class {
      disconnect() {}
      observe() {}
    },
    URLSearchParams,
    window,
  });
  assert.equal((await window.__codeyReloadMcpServers()).ok, true);
  assert.equal(JSON.stringify(requests), JSON.stringify([["config/mcpServer/reload", {}]]));
});

test("settings overlay preloads on a hover dwell, press, or focus but not a drive-by pass", async () => {
  const fixture = createStartupUpdateFixture(async (path) => {
    if (path === "/backend/status") return { status: "ok", availableUpdate: null };
    if (path === "/backend/health") return { status: "ok" };
    throw new Error(`unexpected bridge path: ${path}`);
  });
  await new Promise((resolve) => setImmediate(resolve));
  const button = fixture.document.getElementById("codey-settings-button");
  let loads = 0;
  fixture.window.__codeySettingsOverlay = {
    __codeyLazyLoader: true,
    load: async () => {
      loads += 1;
      throw new Error("passive preload failures stay silent");
    },
    toggle() {},
  };
  const preloadTimer = () => fixture.activeTimers().filter((timer) => timer.delay === 120).at(-1);

  button.dispatchEvent({ type: "pointerenter" });
  const pass = preloadTimer();
  assert.equal(pass?.cleared, false, "hovering schedules a preload");
  button.dispatchEvent({ type: "pointerleave" });
  assert.equal(pass.cleared, true, "a drive-by pass cancels the preload");
  assert.equal(loads, 0);

  button.dispatchEvent({ type: "pointerenter" });
  const dwell = preloadTimer();
  dwell.cleared = true;
  dwell.callback();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(loads, 1);

  button.dispatchEvent({ type: "pointerdown" });
  button.dispatchEvent({ type: "focus" });
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(loads, 3);
  assert.deepEqual(fixture.alerts, []);
});

test("mounts above zh-TW and locale-independent profile footers via React ID, menu trigger, and topology", () => {
  // 1. Traditional Chinese profile labels (zh-TW / zh-HK)
  for (const label of ["開啟個人檔案選單", "帳戶設定", "帳號"]) {
    const { document, stack, profileSlot } = createProfileRailFixture({ label });
    const button = document.getElementById("codey-settings-button");
    assert.ok(button, `button should mount for label "${label}"`);
    assert.equal(button.parentElement, stack);
    assert.equal(button.nextElementSibling, profileSlot);
  }

  // 2. React internal ID (codex.profileFooter.openProfileMenu / openSettings) with non-EN/zh label and no aria-haspopup
  for (const reactId of ["codex.profileFooter.openProfileMenu", "codex.profileFooter.openSettings"]) {
    const header = new FakeElement("header", { right: 1200 });
    const rail = new FakeElement("nav", { right: 52, width: 52, height: 846, top: 44 });
    rail.setAttribute("data-app-navigation-rail", "true");
    const cluster = new FakeElement("div", { right: 44, width: 36, height: 36, top: 850 });
    const stack = new FakeElement("div", { right: 44, width: 36, height: 36, top: 850 });
    const profileSlot = new FakeElement("div", { right: 44, width: 36, height: 36, top: 850 });
    const profile = new FakeElement("button", { right: 44, width: 36, height: 36, top: 850 });
    profile.setAttribute("aria-label", "プロフィールメニューを開く");
    profile.__reactFiber$test = {
      memoizedProps: {},
      return: {
        memoizedProps: { messageId: reactId },
      },
    };
    profileSlot.appendChild(profile);
    stack.appendChild(profileSlot);
    cluster.appendChild(stack);
    rail.appendChild(cluster);
    const documentElement = new FakeElement("html");
    documentElement.append(header, rail);
    const sandbox = createRendererSandbox({ documentElement, header, rail });
    runRendererInShell(sandbox);

    const button = sandbox.document.getElementById("codey-settings-button");
    assert.ok(button, `button should mount via React ID ${reactId}`);
    assert.equal(button.parentElement, stack);
    assert.equal(button.nextElementSibling, profileSlot);
  }

  // 3. aria-haspopup="menu" on arbitrary locale footer button (no React ID, no matching label)
  {
    const header = new FakeElement("header", { right: 1200 });
    const rail = new FakeElement("nav", { right: 52, width: 52, height: 846, top: 44 });
    rail.setAttribute("data-app-navigation-rail", "true");
    const cluster = new FakeElement("div", { right: 44, width: 36, height: 80, top: 806 });
    const stack = new FakeElement("div", { right: 44, width: 36, height: 80, top: 806 });
    const updateSlot = new FakeElement("div", { right: 44, width: 36, height: 36, top: 806 });
    const updateBtn = new FakeElement("button", { right: 44, width: 36, height: 36, top: 806 });
    updateBtn.setAttribute("aria-label", "Aktualisieren");
    updateSlot.appendChild(updateBtn);
    const profileSlot = new FakeElement("div", { right: 44, width: 36, height: 36, top: 850 });
    const profile = new FakeElement("button", { right: 44, width: 36, height: 36, top: 850 });
    profile.setAttribute("aria-label", "Profilmenü öffnen");
    profile.setAttribute("aria-haspopup", "menu");
    profileSlot.appendChild(profile);
    stack.append(updateSlot, profileSlot);
    cluster.appendChild(stack);
    rail.appendChild(cluster);
    const documentElement = new FakeElement("html");
    documentElement.append(header, rail);
    const sandbox = createRendererSandbox({ documentElement, header, rail });
    runRendererInShell(sandbox);

    const button = sandbox.document.getElementById("codey-settings-button");
    assert.ok(button);
    assert.equal(button.parentElement, stack);
    assert.equal(button.nextElementSibling, profileSlot);
  }

  // 4. Topology fallback: bottom footer cluster after scrollable destination rail, with arbitrary locale label and no menu/React signal
  {
    const header = new FakeElement("header", { right: 1200 });
    const rail = new FakeElement("nav", { right: 52, width: 52, height: 846, top: 44 });
    rail.setAttribute("data-app-navigation-rail", "true");
    const divider = new FakeElement("div", { right: 52, width: 1, height: 846, top: 44 });
    divider.setAttribute("aria-hidden", "true");
    const scroller = new FakeElement("div", { right: 46, width: 40, height: 740, top: 50 });
    scroller.classList.add("vertical-scroll-fade-mask", "overflow-y-auto");
    const navHome = new FakeElement("button", { right: 44, width: 36, height: 36, top: 60 });
    navHome.setAttribute("data-sidebar-destination", "builtin:home");
    scroller.appendChild(navHome);
    const cluster = new FakeElement("div", { right: 44, width: 36, height: 36, top: 850 });
    const stack = new FakeElement("div", { right: 44, width: 36, height: 36, top: 850 });
    const emptyTrailing = new FakeElement("div", { visible: false });
    const leadingSlot = new FakeElement("div", { right: 44, width: 36, height: 36, top: 850 });
    const settingsOnlyBtn = new FakeElement("button", { right: 44, width: 36, height: 36, top: 850 });
    settingsOnlyBtn.setAttribute("aria-label", "Einstellungen öffnen");
    leadingSlot.appendChild(settingsOnlyBtn);
    stack.append(emptyTrailing, leadingSlot);
    cluster.appendChild(stack);
    rail.append(divider, scroller, cluster);
    const documentElement = new FakeElement("html");
    documentElement.append(header, rail);
    const sandbox = createRendererSandbox({ documentElement, header, rail });
    runRendererInShell(sandbox);

    const button = sandbox.document.getElementById("codey-settings-button");
    assert.ok(button, "topology fallback should mount in non-EN/zh footer cluster");
    assert.equal(button.parentElement, stack);
    assert.equal(button.nextElementSibling, leadingSlot);
  }
});

test("mounts directly before the unsupported-auth rail settings button and handles transitions without remount loops", () => {
  const header = new FakeElement("header", { right: 1200 });
  const rail = new FakeElement("nav", { right: 52, width: 52, height: 846, top: 44 });
  rail.setAttribute("data-app-navigation-rail", "true");
  const divider = new FakeElement("div", { right: 52, width: 1, height: 846, top: 44 });
  divider.setAttribute("aria-hidden", "true");
  const scroller = new FakeElement("div", { right: 46, width: 40, height: 740, top: 50 });
  scroller.classList.add("vertical-scroll-fade-mask", "overflow-y-auto");
  const navHome = new FakeElement("button", { right: 44, width: 36, height: 36, top: 60 });
  navHome.setAttribute("data-sidebar-destination", "builtin:home");
  scroller.appendChild(navHome);
  const directSettings = new FakeElement("button", { right: 44, width: 36, height: 36, top: 850 });
  const srOnly = new FakeElement("span", { visible: false });
  srOnly.classList.add("sr-only");
  srOnly.textContent = "設定";
  directSettings.appendChild(srOnly);
  rail.append(divider, scroller, directSettings);

  const documentElement = new FakeElement("html");
  documentElement.append(header, rail);
  const sandbox = createRendererSandbox({ documentElement, header, rail });
  runRendererInShell(sandbox);

  const button = sandbox.document.getElementById("codey-settings-button");
  assert.ok(button, "should mount directly inside rail before unsupported-auth settings button");
  assert.equal(button.parentElement, rail);
  assert.equal(button.nextElementSibling, directSettings);
  assert.equal(button.dataset.codeyRailSlot, "true");
  assert.deepEqual(rail.children, [divider, scroller, button, directSettings]);

  // Repeated scans fast-path with zero geometry reads and no remount loop.
  rail.rectReads = 0;
  directSettings.rectReads = 0;
  button.rectReads = 0;
  for (let i = 0; i < 5; i += 1) {
    sandbox.window.__codeyRendererScan();
  }
  assert.equal(rail.rectReads, 0);
  assert.equal(directSettings.rectReads, 0);
  assert.equal(button.rectReads, 0);
  assert.equal(sandbox.document.getElementById("codey-settings-button"), button);

  // Even after headerMountDirty invalidation, it stays cleanly anchored before directSettings.
  sandbox.window.__codeyRendererInvalidateHeaderMount();
  sandbox.window.__codeyRendererScan();
  assert.equal(sandbox.document.getElementById("codey-settings-button"), button);
  assert.equal(button.parentElement, rail);
  assert.equal(button.nextElementSibling, directSettings);

  // When the direct settings button is removed (footer becomes null), the Codey button must unmount rather than anchor on itself or scroller.
  directSettings.remove();
  sandbox.window.__codeyRendererInvalidateHeaderMount();
  sandbox.window.__codeyRendererScan();
  assert.equal(sandbox.document.getElementById("codey-settings-button"), null);
});

test("never misidentifies the scrollable primary destination rail as a footer", () => {
  const buildRailCase = ({
    addDivider = true,
    scrollerClasses = [],
    computedOverflowY = "visible",
    withDestinationAttr = false,
    withMenuButton = false,
    directDestinationButton = false,
  }) => {
    const header = new FakeElement("header", { right: 1200 });
    const rail = new FakeElement("nav", { right: 52, width: 52, height: 846, top: 44 });
    rail.setAttribute("data-app-navigation-rail", "true");
    if (addDivider) {
      const divider = new FakeElement("div", { right: 52, width: 1, height: 846, top: 44 });
      divider.setAttribute("aria-hidden", "true");
      rail.appendChild(divider);
    }
    if (directDestinationButton) {
      const destBtn = new FakeElement("button", { right: 44, width: 36, height: 36, top: 60 });
      destBtn.setAttribute("data-sidebar-destination", "builtin:home");
      rail.appendChild(destBtn);
    } else {
      const scroller = new FakeElement("div", { right: 46, width: 40, height: 740, top: 50 });
      if (scrollerClasses.length > 0) scroller.classList.add(...scrollerClasses);
      const innerList = new FakeElement("div", { right: 44, width: 36, height: 200, top: 50 });
      const home = new FakeElement("button", { right: 44, width: 36, height: 36, top: 60 });
      home.setAttribute("aria-label", "Chats");
      if (withDestinationAttr) home.setAttribute("data-sidebar-destination", "builtin:home");
      const more = new FakeElement("button", { right: 44, width: 36, height: 36, top: 104 });
      more.setAttribute("aria-label", "Explore");
      if (withMenuButton) more.setAttribute("aria-haspopup", "menu");
      innerList.append(home, more);
      scroller.appendChild(innerList);
      rail.appendChild(scroller);
    }
    const documentElement = new FakeElement("html");
    documentElement.append(header, rail);
    const sandbox = createRendererSandbox({ documentElement, header, rail });
    if (computedOverflowY !== "visible") {
      sandbox.window.getComputedStyle = (el) => ({
        display: "flex",
        visibility: "visible",
        overflowY: el.parentElement === rail && el.tagName === "DIV" && el.getAttribute("aria-hidden") !== "true"
          ? computedOverflowY
          : "visible",
      });
    }
    runRendererInShell(sandbox);
    return sandbox.document.getElementById("codey-settings-button");
  };

  assert.equal(
    buildRailCase({ scrollerClasses: ["vertical-scroll-fade-mask", "overflow-y-auto"], withDestinationAttr: true, withMenuButton: true }),
    null,
    "real Codex footerless rail (divider + overflow-y-auto scroller + explore menu) must not mount",
  );
  assert.equal(
    buildRailCase({ scrollerClasses: ["overflow-y-auto"], withMenuButton: true }),
    null,
    "overflow-y-auto scroller without destination attributes must not mount",
  );
  assert.equal(
    buildRailCase({ withDestinationAttr: true, withMenuButton: true }),
    null,
    "container holding [data-sidebar-destination] buttons must not mount",
  );
  assert.equal(
    buildRailCase({ computedOverflowY: "auto", withMenuButton: true }),
    null,
    "container with computed overflowY:auto must not mount",
  );
  assert.equal(
    buildRailCase({ directDestinationButton: true }),
    null,
    "direct [data-sidebar-destination] button under rail must not mount",
  );
});

const createSidebarFooterFixture = ({
  profileLabel = "打开个人资料菜单",
  profileReactId = null,
  quotaLabel = "用量",
  quotaDescription = "5 小时用量：剩余 48%。每周用量：剩余 37%",
  quotaReactId = null,
  withQuota = true,
  withQuotaSvg = true,
  withSuspenseFallback = false,
  withUpdatePill = false,
} = {}) => {
  const navRoot = new FakeElement("div", { right: 320, width: 320, height: 800 });
  navRoot.setAttribute("data-sidebar-navigation-root", "");
  const contents = new FakeElement("div", { right: 320, width: 320, height: 800 });
  contents.classList.add("contents");
  const sidebarNav = new FakeElement("nav", { right: 320, width: 320, height: 720 });
  const sidebarScroll = new FakeElement("div", { right: 320, width: 320, height: 620 });
  sidebarScroll.setAttribute("data-app-action-sidebar-scroll", "");
  sidebarNav.appendChild(sidebarScroll);

  const footerSlot = new FakeElement("div", { right: 320, width: 320, height: 56, top: 744 });
  footerSlot.classList.add("relative", "z-20", "shrink-0");
  const footerCard = new FakeElement("div", { right: 320, width: 320, height: 46, top: 754 });
  footerCard.classList.add("relative", "shrink-0", "w-full");
  const divider = new FakeElement("div", { right: 320, width: 320, height: 1, top: 754 });
  divider.setAttribute("aria-hidden", "true");
  const row = new FakeElement("div", { right: 320, width: 320, height: 46, top: 754 });
  row.classList.add("flex", "items-center", "h-toolbar", "gap-2", "px-row-x");

  const leading = new FakeElement("div", { right: 260, width: 240, height: 36, top: 759 });
  leading.classList.add("min-w-0", "flex-1");
  const sidebarItem = new FakeElement("div", { right: 260, width: 240, height: 36, top: 759 });
  sidebarItem.classList.add("flex", "min-w-0", "flex-1", "items-center", "gap-0", "sidebar-item");
  const profileButton = new FakeElement("button", { right: 240, width: 220, height: 36, top: 759 });
  if (profileLabel) profileButton.setAttribute("aria-label", profileLabel);
  if (profileReactId) {
    profileButton.__reactFiber$test = {
      memoizedProps: {},
      return: { memoizedProps: { messageId: profileReactId } },
    };
  }
  sidebarItem.appendChild(profileButton);
  leading.appendChild(sidebarItem);

  const trailing = new FakeElement("div", { right: 312, width: 36, height: 36, top: 759 });
  trailing.classList.add("flex", "items-center", "empty:hidden", "gap-1", "pe-row-x");

  let quotaButton = null;
  if (withSuspenseFallback) {
    quotaButton = new FakeElement("button", { right: 312, width: 36, height: 36, top: 759 });
    quotaButton.setAttribute("aria-hidden", "true");
    quotaButton.setAttribute("data-uniform", "");
    quotaButton.disabled = true;
    trailing.appendChild(quotaButton);
  } else if (withQuota) {
    quotaButton = new FakeElement("button", { right: 312, width: 36, height: 36, top: 759 });
    quotaButton.setAttribute("data-uniform", "");
    if (quotaLabel) quotaButton.setAttribute("aria-label", quotaLabel);
    if (quotaDescription) quotaButton.setAttribute("aria-description", quotaDescription);
    if (quotaReactId) {
      quotaButton.__reactFiber$test = {
        memoizedProps: {},
        return: { memoizedProps: { messageId: quotaReactId } },
      };
    }
    if (withQuotaSvg) {
      const svg = new FakeElement("svg", { right: 306, width: 24, height: 24, top: 765 });
      svg.setAttribute("viewBox", "2.5 2.5 27 27");
      quotaButton.appendChild(svg);
    }
    trailing.appendChild(quotaButton);
  }

  let updatePill = null;
  if (withUpdatePill) {
    updatePill = new FakeElement("button", { right: 312, width: 20, height: 20, top: 767 });
    updatePill.classList.add("rounded-full", "bg-accent-solid", "h-5");
    updatePill.setAttribute("aria-label", "更新可用");
    trailing.appendChild(updatePill);
  }

  row.append(leading, trailing);
  footerCard.append(divider, row);
  footerSlot.appendChild(footerCard);
  contents.append(sidebarNav, footerSlot);
  navRoot.appendChild(contents);

  const documentElement = new FakeElement("html", { right: 1200, width: 1200, height: 800 });
  documentElement.appendChild(navRoot);
  const timers = new Map();
  let timerSequence = 0;
  const document = {
    body: new FakeElement("body"),
    documentElement,
    visibilityState: "visible",
    createElement: (tag) => new FakeElement(tag),
    getElementById: (id) => documentElement.querySelector(`#${id}`),
    querySelector: (selector) => documentElement.querySelector(selector),
    querySelectorAll: (selector) => documentElement.querySelectorAll(selector),
  };
  const window = {
    addEventListener() {},
    clearTimeout: (id) => timers.delete(id),
    dispatchEvent() {},
    getComputedStyle: (element) => ({
      display: element.visible ? "flex" : "none",
      visibility: element.visible ? "visible" : "hidden",
      position: element === footerSlot ? "relative" : "static",
      bottom: "auto",
      flexShrink: element === footerSlot ? "0" : "1",
    }),
    localStorage: { getItem: () => null, key: () => null, length: 0, setItem() {} },
    setTimeout: (handler) => {
      timerSequence += 1;
      timers.set(timerSequence, handler);
      return timerSequence;
    },
  };
  window.window = window;
  return {
    document,
    documentElement,
    footerCard,
    footerSlot,
    navRoot,
    profileButton,
    quotaButton,
    row,
    timers,
    trailing,
    updatePill,
    window,
  };
};

test("mounts left of the right-side quota icon in the 26.1204 single-sidebar footer and coexists with account usage", async () => {
  const fixture = createSidebarFooterFixture({ withUpdatePill: true });
  const resetsAt = Math.floor(Date.now() / 1000) + 4 * 3600;
  fixture.window.__codeyReadAccountRateLimits = async () => ({ status: "unavailable" });
  fixture.window.__codexSessionDeleteBridge = async (path) => (
    path === "/account/usage"
      ? {
          status: "ok",
          planType: "plus",
          fetchedAt: Math.floor(Date.now() / 1000),
          primary: { usedPercent: 52, windowMinutes: 300, resetsAt },
          secondary: { usedPercent: 63, windowMinutes: 10080, resetsAt },
        }
      : { status: "ok" }
  );

  runRendererInShell(fixture);

  const button = fixture.document.getElementById("codey-settings-button");
  assert.ok(button, "Codey button should mount in single-sidebar footer");
  assert.equal(button.parentElement, fixture.trailing);
  assert.equal(button.nextElementSibling, fixture.quotaButton);
  assert.deepEqual(fixture.trailing.children, [button, fixture.quotaButton, fixture.updatePill]);
  assert.equal(button.dataset.codeySidebarSlot, "true");
  assert.equal(button.dataset.codeyRailSlot, undefined);
  assert.equal(button.hasAttribute("data-codey-rail-slot"), false);

  const injectedStyle = fixture.document.getElementById("codey-core-injected-style");
  assert.match(
    injectedStyle.textContent,
    /#codey-settings-button\[data-codey-sidebar-slot="true"\] \{[^}]*width: var\(--control-size-lg, 36px\);/,
  );

  // Stable repeat scans must skip geometry reads.
  fixture.navRoot.rectReads = 0;
  fixture.trailing.rectReads = 0;
  fixture.quotaButton.rectReads = 0;
  fixture.window.__codeyRendererScan();
  assert.equal(fixture.navRoot.rectReads, 0);
  assert.equal(fixture.trailing.rectReads, 0);
  assert.equal(fixture.quotaButton.rectReads, 0);

  // Account usage mounts in the same footer slot above the profile/quota row without disturbing the button.
  await fixture.window.__codeyRefreshAccountUsage();
  const usage = fixture.document.getElementById("codey-account-usage");
  assert.ok(usage);
  assert.equal(usage.parentElement, fixture.footerSlot);
  assert.deepEqual(fixture.footerSlot.children, [usage, fixture.footerCard]);
  assert.deepEqual(fixture.trailing.children, [button, fixture.quotaButton, fixture.updatePill]);

  // Modal aria-hidden keeps the button mounted; [hidden] or detaching unmounts it until restored.
  fixture.navRoot.setAttribute("aria-hidden", "true");
  fixture.window.__codeyRendererScan();
  assert.equal(fixture.document.getElementById("codey-settings-button"), button);
  fixture.navRoot.removeAttribute("aria-hidden");

  fixture.navRoot.setAttribute("hidden", "");
  fixture.window.__codeyRendererScan();
  assert.equal(fixture.document.getElementById("codey-settings-button"), null);
  fixture.navRoot.removeAttribute("hidden");
  fixture.window.__codeyRendererScan();
  assert.equal(fixture.document.getElementById("codey-settings-button").parentElement, fixture.trailing);

  fixture.navRoot.remove();
  fixture.window.__codeyRendererScan();
  assert.equal(fixture.document.getElementById("codey-settings-button"), null);
  fixture.documentElement.appendChild(fixture.navRoot);
  fixture.window.__codeyRendererScan();
  assert.equal(fixture.document.getElementById("codey-settings-button").nextElementSibling, fixture.quotaButton);
});

test("detects sidebar footer quota icons locale-independently via React ID, SVG viewBox, Suspense fallback, and empty trailing transitions", () => {
  // 1. React internal ID with non-EN/zh labels
  {
    const fixture = createSidebarFooterFixture({
      profileLabel: "プロフィールメニューを開く",
      profileReactId: "codex.profileFooter.openProfileMenu",
      quotaLabel: "使用状況",
      quotaDescription: "",
      quotaReactId: "codex.ambientUsage.railMenu.usage",
      withQuotaSvg: false,
      withUpdatePill: true,
    });
    runRendererInShell(fixture);
    const button = fixture.document.getElementById("codey-settings-button");
    assert.ok(button);
    assert.deepEqual(fixture.trailing.children, [button, fixture.quotaButton, fixture.updatePill]);
  }

  // 2. Double-arc gauge SVG viewBox with arbitrary locale label and no React fiber
  {
    const fixture = createSidebarFooterFixture({
      profileLabel: "Profilmenü öffnen",
      quotaLabel: "Kontingent",
      quotaDescription: "",
      withQuotaSvg: true,
    });
    runRendererInShell(fixture);
    const button = fixture.document.getElementById("codey-settings-button");
    assert.ok(button);
    assert.equal(button.parentElement, fixture.trailing);
    assert.equal(button.nextElementSibling, fixture.quotaButton);
  }

  // 3. Suspense fallback -> resolved AmbientUsageRailMenu button transition
  {
    const fixture = createSidebarFooterFixture({
      withQuota: false,
      withSuspenseFallback: true,
    });
    runRendererInShell(fixture);
    const button = fixture.document.getElementById("codey-settings-button");
    assert.ok(button);
    assert.deepEqual(fixture.trailing.children, [button, fixture.quotaButton]);

    const resolvedQuota = new FakeElement("button", { right: 312, width: 36, height: 36, top: 759 });
    resolvedQuota.setAttribute("aria-label", "Usage");
    resolvedQuota.setAttribute("data-uniform", "");
    fixture.quotaButton.remove();
    fixture.trailing.appendChild(resolvedQuota);
    fixture.window.__codeyRendererScan();
    assert.deepEqual(fixture.trailing.children, [button, resolvedQuota]);

    resolvedQuota.rectReads = 0;
    fixture.window.__codeyRendererScan();
    assert.equal(resolvedQuota.rectReads, 0, "re-anchored sidebar button fast-paths subsequent scans");
  }

  // 4. Initially empty trailing slot -> native quota button prepended or appended later
  {
    const fixture = createSidebarFooterFixture({
      withQuota: false,
      withSuspenseFallback: false,
    });
    runRendererInShell(fixture);
    const button = fixture.document.getElementById("codey-settings-button");
    assert.ok(button, "Codey button still mounts in trailing slot when quota icon is absent");
    assert.deepEqual(fixture.trailing.children, [button]);

    const lateQuota = new FakeElement("button", { right: 312, width: 36, height: 36, top: 759 });
    lateQuota.setAttribute("aria-label", "用量");
    lateQuota.setAttribute("data-uniform", "");
    fixture.trailing.insertBefore(lateQuota, button);
    assert.deepEqual(fixture.trailing.children, [lateQuota, button]);

    fixture.window.__codeyRendererScan();
    assert.deepEqual(
      fixture.trailing.children,
      [button, lateQuota],
      "prepended native quota button must re-anchor Codey button back to its left",
    );
  }
});

