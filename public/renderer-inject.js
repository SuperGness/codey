// Lightweight renderer bootstrap injected by the Codey CDP launcher.
// The heavier session/sidebar tools live in codey-inject.js and are loaded
// after sidebar interaction or once the renderer has idle time.
(() => {
  const rendererCoreAlreadyLoaded = window.__codeyRendererCoreLoaded === true;
  window.__codeyRendererModuleReady = true;

  const sessionToolsLoadPath = "/internal/codey/session-tools/load";
  const updateCheckPath = "/api/check_for_updates";
  const backendStatusPath = "/backend/status";
  const backendHealthPath = "/backend/health";
  const accountUsagePath = "/account/usage";
  const buttonId = "codey-settings-button";
  const accountUsageId = "codey-account-usage";
  const styleId = "codey-core-injected-style";
  const updateAvailableEvent = "codey-update-availability-changed";
  const runtimeHealthEvent = "codey-runtime-health-changed";
  const configChangedEvent = "codey:config-changed";
  const updateCheckIntervalMs = 30 * 60 * 1000;
  const updateCheckTimeoutMs = 10_000;
  const runtimeHealthCheckIntervalMs = 30_000;
  const runtimeHealthCheckTimeoutMs = 3_000;
  const runtimeHealthFailureRetryMs = 1_000;
  const runtimeHealthFailureThreshold = 2;
  // 判定中断后加密复查，看门狗修好桥接后红色状态能尽快解除。
  const runtimeHealthUnavailableRetryMs = 5_000;
  // 超时回调比预算晚到这么久，说明是页面主线程自己卡住，无法据此判断后端。
  const runtimeHealthStallToleranceMs = 1_500;
  // 系统睡眠会同时冻结页面和后端，唤醒瞬间所有进程一起恢复，
  // 3 秒的往返预算不足以判断 Codey 是否真的退出。排程间隔远超定时器
  // 周期即视为刚从睡眠恢复，在这段宽限期内放宽超时与失败阈值。
  const runtimeHealthResumeGapMs = 90_000;
  const runtimeHealthResumeGraceMs = 120_000;
  const runtimeHealthResumeTimeoutMs = 8_000;
  const runtimeHealthResumeFailureThreshold = 4;
  const accountUsageRefreshIntervalMs = 60_000;
  const accountUsageTimeoutMs = 8_000;
  const sessionToolsIdleLoadTimeoutMs = 5_000;
  const sidebarSelector = [
    "[data-app-action-sidebar-scroll]",
    "[data-app-action-sidebar-section]",
    "[data-app-action-sidebar-thread-row]",
    "[data-app-action-sidebar-project-row]",
    "[data-app-action-sidebar-thread-id][data-app-action-sidebar-thread-title]",
  ].join(", ");
  // Codex 把左侧图标栏收进 nav[data-app-navigation-rail]，新版单侧边栏则把
  // 账号与右侧额度按钮放进 [data-sidebar-navigation-root] 底部尾槽。
  const navigationRailSelector = "[data-app-navigation-rail]";
  const sidebarNavigationRootSelector = "[data-sidebar-navigation-root]";
  const railHelpLabelPattern = /帮助|說明|help/i;
  const railProfileLabelPattern = /个人资料|個人檔案|账户|帳戶|账号|帳號|profile|account/i;
  const railProfileReactIds = new Set([
    "codex.profileFooter.openProfileMenu",
    "codex.profileFooter.openSettings",
    "codex.profileFooter.settingsFallback",
    "codex.profileFooter.workspaceFallback",
    "codex.profileDropdown.profile",
  ]);
  const sidebarUsageLabelPattern = /^(?:用量|使用量|额度|額度|usage|using credits|out of usage)$/i;
  const sidebarUsageDescriptionPattern = /(?:5\s*[- ]?\s*hour|weekly|luna reserve|credit(?:s)?\s+left|5\s*小时|每周|周额度|剩余)/i;
  const ambientUsageReactIdPattern = /^(?:codex\.)?ambientUsage\./;
  const bootstrapProbeSelector = `${navigationRailSelector}, ${sidebarNavigationRootSelector}, ${sidebarSelector}`;
  const settingsIcon = `
    <img class="codey-settings-icon" src="__CODEY_APP_ICON_DATA_URL__" alt="" aria-hidden="true" draggable="false">
  `;
  let sessionToolsLoadPromise = null;
  let scanTimer = 0;
  let updateCheckTimer = 0;
  let updateCheckInFlight = false;
  let codeyUpdatePolicy = null;
  let updateCheckGeneration = 0;
  let runtimeHealthTimer = 0;
  let runtimeHealthCheckPromise = null;
  let runtimeHealthFailures = 0;
  let runtimeHealthState = "checking";
  let runtimeHealthMessage = "";
  let runtimeHealthObservedAt = 0;
  let runtimeHealthLastCheckAt = 0;
  let runtimeHealthResumeGraceUntil = 0;
  let settingsOpenPending = false;
  let accountUsageTimer = 0;
  let accountUsageCheckInFlight = false;
  let accountUsagePollingEnabled = true;
  let accountUsageLastResult = null;
  let sessionToolsInteractionArmed = false;
  let sessionToolsIdleLoadScheduled = false;
  let bootstrapObserver = null;
  let openStateObserver = null;
  let ensureOpenStateObserver = null;
  let headerMountDirty = true;
  let mountedButtonHost = null;
  const openWithinAttribute = "data-codey-open-within";
  const openStateCssPatchedMarker = "--codey-css-open-state-has-patched";
  const openWithinClassesMetaPattern = /--codey-open-within-classes\s*:\s*["']([^"']*)["']/;
  const openStateCssPatchedDatasetKey = "data-codey-open-state-patched";
  const openWithinAncestorClasses = [
    "group",
    "group/project-source",
    "has-[[data-state=open]]:opacity-100",
    "has-[[data-state=open]]:pointer-events-auto",
    "has-data-[state=open]:opacity-100",
  ];
  const openWithinButtonAncestorClass = "has-[button[data-state=open]]:opacity-100";
  const openWithinDynamicAncestorClasses = new Set(openWithinAncestorClasses);
  const openWithinDynamicButtonAncestorClasses = new Set([
    openWithinButtonAncestorClass,
  ]);
  const openWithinDynamicDirectClasses = new Set();
  const openWithinHashedCardClassPattern = /^card-[A-Za-z0-9_-]{4,}$/;
  const boundStylesheetLinks = new WeakSet();
  const openStateCssDataStateHasPattern =
    /:has\(\s*(?::is\(\s*)?(?:button)?\[\s*data-state\s*=\s*(?:"open"|'open'|open)\s*\]\s*\)?\s*\)/g;
  const openStateElements = new Set();
  const syncedOpenContainers = new Set();

  const queryWithin = (root, selector) => {
    const matches = [];
    if (root instanceof HTMLElement && typeof root.matches === "function" && root.matches(selector)) {
      matches.push(root);
    }
    if (root && typeof root.querySelectorAll === "function") {
      matches.push(...root.querySelectorAll(selector));
    }
    return matches;
  };

  const callBridge = (path, payload = {}, options = {}) => {
    if (typeof window.__codeySharedRuntime?.callBridge === "function") {
      return window.__codeySharedRuntime.callBridge(path, payload, options);
    }
    if (typeof window.__codexSessionDeleteBridge === "function") {
      return window.__codexSessionDeleteBridge(path, payload, options);
    }
    return Promise.resolve({
      status: "failed",
      code: "bridge_unavailable",
      message: "Codey bridge 不可用",
    });
  };

  const addStyle = () => {
    if (document.getElementById(styleId)) return;
    const style = document.createElement("style");
    style.id = styleId;
    const reducedMotion = `
      :is(#${buttonId}, #${accountUsageId}), :is(#${buttonId}, #${accountUsageId}) * {
        animation: none !important; transition: none !important;
      }`;
    style.textContent = `
      /* Codex 原生小按钮：28×28、圆角 12.5px、图标继承按钮前景色，
         Codey 入口按同一套数值对齐，保证与相邻原生按钮同色同尺寸。 */
      #${buttonId} { --codey-icon-size: 16px; --codey-icon-color: currentColor; -webkit-app-region: no-drag !important; pointer-events: auto !important; position: relative; z-index: 2147483641; display: inline-grid; place-items: center; flex: 0 0 auto; width: 32px; height: 32px; border: 0; border-radius: 12.5px; padding: 0; margin-inline-start: 8px; margin-inline-end: 18px; background: transparent; color: inherit; cursor: pointer; opacity: .86; user-select: none; transition: background .15s ease, opacity .15s ease, transform .15s ease; }
      #${buttonId}[data-codey-rail-slot="true"] { --codey-icon-size: 20px; box-sizing: border-box; flex: 0 0 auto; width: 36px; height: 36px; margin: 0; border-radius: 12.5px; color: color-mix(in srgb, CanvasText 52%, transparent); }
      #${buttonId}[data-codey-rail-slot="true"] .codey-settings-icon { width: 20px; height: 20px; }
      #${buttonId}[data-codey-rail-slot="true"]:hover { color: CanvasText; }
      #${buttonId}[data-codey-rail-slot="true"]::after { top: 4px; right: 4px; }
      #${buttonId}[data-codey-sidebar-slot="true"] { --codey-icon-size: var(--control-icon-size-lg, 20px); box-sizing: border-box; flex: 0 0 auto; width: var(--control-size-lg, 36px); height: var(--control-size-lg, 36px); margin: 0; border-radius: var(--control-radius-md, 8px); color: var(--color-text-tertiary, color-mix(in srgb, CanvasText 52%, transparent)); }
      #${buttonId}[data-codey-sidebar-slot="true"] .codey-settings-icon { width: var(--codey-icon-size); height: var(--codey-icon-size); }
      #${buttonId}[data-codey-sidebar-slot="true"]:hover { background: var(--color-background-secondary-ghost-hover, rgba(127, 127, 127, .14)); color: var(--color-text-emphasis, CanvasText); opacity: 1; }
      #${buttonId}[data-codey-sidebar-slot="true"]::after { top: 4px; right: 4px; }
      #${buttonId}:hover { background: rgba(127, 127, 127, .14); opacity: 1; }
      #${buttonId}:active { transform: translateY(1px); }
      #${buttonId}:focus-visible { outline: 2px solid rgba(139, 151, 255, .72); outline-offset: 2px; }
      #${buttonId} .codey-settings-icon { display: block; flex: 0 0 auto; width: var(--codey-icon-size); height: var(--codey-icon-size); object-fit: contain; }
      #${buttonId} .codey-settings-label { position: absolute; width: 1px; height: 1px; margin: -1px; padding: 0; overflow: hidden; clip: rect(0 0 0 0); white-space: nowrap; border: 0; }
      #${buttonId} .codey-runtime-badge { position: absolute; top: -2px; right: -2px; display: grid; width: 13px; height: 13px; place-items: center; border: 2px solid Canvas; border-radius: 999px; background: #ff453a; color: #fff; font: 800 9px/1 -apple-system, BlinkMacSystemFont, sans-serif; opacity: 0; transform: scale(.65); transition: opacity .15s ease, transform .15s ease; pointer-events: none; }
      #${buttonId}[data-codey-runtime-state="unavailable"] { background: rgba(255, 69, 58, .12); color: #ff453a; opacity: 1; }
      #${buttonId}[data-codey-runtime-state="unavailable"]:hover { background: rgba(255, 69, 58, .2); }
      #${buttonId}[data-codey-runtime-state="unavailable"] .codey-runtime-badge { opacity: 1; transform: scale(1); }
      #${buttonId}::after { content: ""; position: absolute; top: 5px; right: 5px; width: 7px; height: 7px; border-radius: 999px; background: #ff3b30; box-shadow: 0 0 0 2px Canvas; opacity: 0; transform: scale(.7); transition: opacity .15s ease, transform .15s ease; pointer-events: none; }
      #${buttonId}[data-codey-update-available="true"]::after { opacity: 1; transform: scale(1); }
      #${buttonId}[data-codey-runtime-state="unavailable"][data-codey-update-available="true"]::after { top: auto; right: 3px; bottom: 3px; width: 5px; height: 5px; }
      /* 跟随宿主 color-scheme；明确的主题类优先于系统偏好。iOS 液态玻璃质感。 */
      @font-face { font-family: "Codey Chakra Petch"; font-style: normal; font-weight: 600 700; font-display: block; src: url("data:font/woff2;base64,d09GMgABAAAAAARcAA0AAAAACIgAAAQMAAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAG1wcLgZgAEQRCAqGXIUBCxwAATYCJAM0BCAFhCwHIBuwBsgEHvh38z03BAvwppal4lhFDWpG/WItzPSLibnyw/1M/2icgGuh2VB/5FtEWSRl4TDB1jrbrpsPW/FA+FSi85i+PDIj3o4ANPKpwNTS1hNg+/B8Msr2ydX5NbZHJaD+DTlyaTOKbYDn6ioKNgQ4NxIItnUL7NpvSb/ClRRSqLkz5ig2PlJQapR7MZcpRytjQHcvR8zgF/lLscOShbaVeze3dOtciE6l6cP/nwX1Q6VMF+IUExY/K/dKqY4JUKDHbg8Q2qvi3SvYFsd1sqg8E2yAePPSH6W/SL+8GVHkC0Q6zVYjcLW8XdmdgPxoFxUbgJqCAhDQK5o1ydlmVbXZrNvu4TBvv63NtsVmU4j6122zLtUZMjvVUdOoK6gEnKP1pjqtRqmdDYhRh6qNrog6rQZNjLqCLOLCOSoc1DrqRb4mHAVLnjcwSMAZcooVh+JAQxs1aWOseWCd0+TCiStIwHkUK9p21mHHzCn1ok4LUCuFU7hY1UNieIjHTa5AavTjPcrEBrQRcb62ydGFnkkxyrpCW3GsapMFIl/LJW9pVj86+YDxJ8568qy50sm8ScoSryYSZYk267fEPQffczt+ATfkn957yE3zkXtTZJ+50tbOxbSn4lLuLuWZC9XayuavGDKaauVWNtJPJp9MR7ie1lRUylwp79/beEj/R24mjxg6quzGSx4PJoNHpsw/+dXnM7ZQKDdTndzM+QyufptcPtwaDv8gZSFl8lMp3VIupiqNG43LrnxHyo+k9P+cMI4xju/oChks1Nlnkt8evnP1ifjk/d+33CylW8qbW76/X8qmP88xlo0bjWXjrhwjbjxqxA2q5XjKbVxtXJR6T8rPpPTL/d8r9+nNhoYN41bjBIOcc17s777++v1/vvDOWOvSeVOUNwYODVRhomp1vT4TmUC8hbveeftYeb89uVfObzWr6cl70jUPnXutddKff/l/ff0+rd6kfILC+iPjG5Oex/qP/+v5/Q73rtSaKTJfSy4TYWr+rcizl4lB2UerIUCbJUJrRlBmKlCjlioZZORS/ksBvkuQStnPRjJV6zDwwHddjY/mDM6t28d8ptoykgp35HfuR6L/XUhNl3ClVMThdaqaJgNSCTgm7BW+BVZIkiVOFBw8JQmyyRpykFrhJfFQYNzE2WcFDP2300Mwq80g2mWeAJZKEWKWIJmKEWWSEJTZ3OyhGFB0fbryltxr9WLuWmWcfksRYBS8a18ll341Gy8ij9+vC1xt4+c200I0+6OCsqKQtNtsMb5wDrh9W7kuhjh8vPiosG8C0S+hn5h5gU+LrLBHaDRqvEFbvHSQS6l7rE+JdYW2lex8Wkl0hYkTwEKFENofwsYRH9xdpvXtHyPs5o+Gs9G34KQAA") format("woff2"); unicode-range: U+25, U+30-39; }
      #${accountUsageId} { --codey-usage-ink: light-dark(#1d1d1f, #f5f5f7); --codey-usage-muted: light-dark(#86868b, #98989d); --codey-usage-line: light-dark(rgba(60, 60, 67, .08), rgba(235, 235, 245, .09)); --codey-usage-track: light-dark(rgba(0, 0, 0, .06), rgba(255, 255, 255, .09)); -webkit-app-region: no-drag !important; position: relative; display: block; box-sizing: border-box; width: 100%; min-width: 0; padding: 9px 14px 11px; border: 0; border-radius: 12px 12px 0 0; --codey-usage-surface: light-dark(#ffffff, #222226); --codey-usage-ring: light-dark(rgba(0, 0, 0, .065), rgba(255, 255, 255, .08)); background: linear-gradient(180deg, var(--codey-usage-surface) 0%, var(--codey-usage-surface) calc(100% - 16px), color-mix(in srgb, var(--codey-usage-surface) 0%, transparent) 100%); box-shadow: 0 -2px 8px -3px light-dark(rgba(0, 0, 0, .06), rgba(0, 0, 0, .35)); color: var(--codey-usage-ink); container-type: inline-size; font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", "SF Pro Display", "PingFang SC", "Helvetica Neue", sans-serif; line-height: 1.4; pointer-events: auto !important; user-select: none; transition: box-shadow .18s ease; }
      #${accountUsageId}::before { content: ""; position: absolute; inset: 0; z-index: 0; box-sizing: border-box; border: 1px solid var(--codey-usage-ring); border-bottom: 0; border-radius: inherit; pointer-events: none; -webkit-mask: linear-gradient(180deg, #000 0%, #000 45%, transparent 100%); mask: linear-gradient(180deg, #000 0%, #000 45%, transparent 100%); transition: border-color .18s ease; }
      #${accountUsageId} > * { position: relative; }
      #${accountUsageId} > .codey-usage-details { position: absolute; }
      :where(.light, [data-theme="light"]) #${accountUsageId} { color-scheme: light; }
      :where(.dark, [data-theme="dark"]) #${accountUsageId} { color-scheme: dark; }
      #${accountUsageId}:hover { --codey-usage-ring: light-dark(rgba(0, 0, 0, .1), rgba(255, 255, 255, .13)); box-shadow: 0 -3px 12px -4px light-dark(rgba(0, 0, 0, .09), rgba(0, 0, 0, .45)); }
      #${accountUsageId}[data-codey-state="stale"] .codey-usage-details-updated::before { content: "上次成功数据 · "; }
      #${accountUsageId}[data-codey-state="error"] { padding-block: 7px 9px; color: color-mix(in srgb, CanvasText 58%, transparent); font-size: 10px; }
      #${accountUsageId} .codey-usage-list { display: grid; min-width: 0; grid-template-columns: minmax(0, 1fr); }
      #${accountUsageId} .codey-usage-segment, #${accountUsageId} .codey-usage-detail-row { --codey-usage-accent: light-dark(#128a68, #32c48d); --codey-usage-accent-bg: light-dark(rgba(18, 138, 104, .12), rgba(50, 196, 141, .18)); min-width: 0; }
      #${accountUsageId} .codey-usage-segment { display: grid; grid-template-columns: minmax(0, 1fr) auto; align-items: center; column-gap: 8px; row-gap: 3px; }
      #${accountUsageId}[data-window-count="1"]:has(.codey-usage-segment[data-window="weekly"]) { padding: 9px 14px 10px; }
      #${accountUsageId}[data-window-count="1"] .codey-usage-segment[data-window="weekly"] { column-gap: 14px; row-gap: 0; }
      #${accountUsageId}[data-window-count="1"] .codey-usage-segment[data-window="weekly"] .codey-usage-value { grid-area: 1 / 2 / 4 / 3; align-self: center; font-size: 29px; line-height: 1; }
      #${accountUsageId}[data-window-count="1"] .codey-usage-segment[data-window="weekly"] .codey-usage-meter { grid-area: 2 / 1 / 3 / 2; height: 4.5px; min-height: 4.5px; max-height: 4.5px; margin-top: 7px; margin-bottom: 6px; box-shadow: none; }
      #${accountUsageId}[data-window-count="1"] .codey-usage-segment[data-window="weekly"] .codey-usage-reset { grid-area: 3 / 1 / 4 / 2; }
      #${accountUsageId} .codey-usage-segment + .codey-usage-segment { margin-top: 9px; padding-top: 9px; border-top: 1px solid var(--codey-usage-line); }
      #${accountUsageId}[data-window-count="2"] .codey-usage-list { grid-template-columns: repeat(2, minmax(0, 1fr)); column-gap: 12px; }
      #${accountUsageId}[data-window-count="2"] .codey-usage-segment + .codey-usage-segment { margin-top: 0; padding-top: 0; border-top: 0; padding-inline-start: 12px; border-inline-start: 1px solid var(--codey-usage-line); }
      #${accountUsageId}[data-window-count="2"] .codey-usage-value { font-size: 25px; }
      #${accountUsageId}[data-window-count="2"] .codey-usage-list:has(.codey-usage-plan-tag) { grid-template-columns: minmax(0, 1.12fr) minmax(0, 1fr); }
      #${accountUsageId} .codey-usage-overview > * { flex-shrink: 0; }
      #${accountUsageId} .codey-usage-overview .codey-usage-window-label { flex-shrink: 1; }
      #${accountUsageId} .codey-usage-overview { display: flex; grid-area: 1 / 1; min-width: 0; min-height: 18px; align-items: center; gap: 6px; }
      #${accountUsageId} .codey-usage-window-label { min-width: 0; overflow: hidden; color: var(--codey-usage-ink); font-size: 12px; font-weight: 600; line-height: 1.3; text-overflow: ellipsis; white-space: nowrap; }
      #${accountUsageId} .codey-usage-plan-tag { flex: 0 0 auto; overflow: hidden; max-width: 48%; border: 1px solid color-mix(in srgb, #0a84ff 28%, transparent); border-radius: 999px; padding: 1.5px 6.5px; background: color-mix(in srgb, #0a84ff 13%, transparent); color: light-dark(#0068cc, #69b1ff); font-size: 10px; font-weight: 650; letter-spacing: .01em; line-height: 1.3; text-overflow: ellipsis; white-space: nowrap; box-shadow: inset 0 1px 0 light-dark(rgba(255, 255, 255, .65), rgba(255, 255, 255, .14)); }
      #${accountUsageId} .codey-usage-plan-tag[data-plan="plus"] { border-color: light-dark(#8fd1c1, #37695e); background: linear-gradient(135deg, light-dark(#ebfaf6, #1f4a42), light-dark(#d5f2ea, #15352f)); color: light-dark(#0d6e66, #99e2ce); }
      #${accountUsageId} .codey-usage-plan-tag[data-pro-tier] { display: inline-flex; align-items: center; gap: 3px; padding-inline: 5.5px 6.5px; }
      #${accountUsageId} .codey-usage-plan-tag[data-pro-tier]::before { content: ""; flex: 0 0 auto; width: 10.5px; height: 10.5px; background: currentColor; -webkit-mask: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='black' stroke-width='2.3' stroke-linecap='round' stroke-linejoin='round'%3E%3Cpath d='M16 18a2 2 0 0 1 2 2a2 2 0 0 1 2 -2a2 2 0 0 1 -2 -2a2 2 0 0 1 -2 2m0 -12a2 2 0 0 1 2 2a2 2 0 0 1 2 -2a2 2 0 0 1 -2 -2a2 2 0 0 1 -2 2m-7 12a6 6 0 0 1 6 -6a6 6 0 0 1 -6 -6a6 6 0 0 1 -6 6a6 6 0 0 1 6 6'/%3E%3C/svg%3E") no-repeat center / contain; mask: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='black' stroke-width='2.3' stroke-linecap='round' stroke-linejoin='round'%3E%3Cpath d='M16 18a2 2 0 0 1 2 2a2 2 0 0 1 2 -2a2 2 0 0 1 -2 -2a2 2 0 0 1 -2 2m0 -12a2 2 0 0 1 2 2a2 2 0 0 1 2 -2a2 2 0 0 1 -2 -2a2 2 0 0 1 -2 2m-7 12a6 6 0 0 1 6 -6a6 6 0 0 1 -6 -6a6 6 0 0 1 -6 6a6 6 0 0 1 6 6'/%3E%3C/svg%3E") no-repeat center / contain; }
      #${accountUsageId} .codey-usage-plan-tag[data-pro-tier="100"] { border-color: light-dark(#94a3b8, #64748b); background: linear-gradient(135deg, light-dark(#f8fafc, #475569) 0%, light-dark(#e2e8f0, #334155) 52%, light-dark(#cbd5e1, #1e293b) 100%); color: light-dark(#1e293b, #f1f5f9); box-shadow: inset 0 1px 0 light-dark(rgba(255, 255, 255, .85), rgba(255, 255, 255, .2)), 0 1px 2.5px light-dark(rgba(100, 116, 139, .18), rgba(0, 0, 0, .3)); }
      #${accountUsageId} .codey-usage-plan-tag[data-pro-tier="200"] { border-color: light-dark(#d4a134, #b88a2e); background: linear-gradient(135deg, light-dark(#fff3c4, #634816) 0%, light-dark(#f7d774, #46310d) 52%, light-dark(#e8b949, #332208) 100%); color: light-dark(#5c3904, #ffe299); box-shadow: inset 0 1px 0 light-dark(rgba(255, 255, 255, .78), rgba(255, 232, 163, .28)), 0 1px 3px light-dark(rgba(212, 161, 52, .26), rgba(0, 0, 0, .35)); }
      #${accountUsageId} .codey-usage-plan-tag[data-pro-tier="500"] { border-color: light-dark(#c69d45, #d4ac54); background: linear-gradient(135deg, light-dark(#3a2d24, #46362b) 0%, light-dark(#1f1814, #281f19) 55%, light-dark(#120e0c, #17120f) 100%); color: light-dark(#ffe4a0, #ffebb5); box-shadow: inset 0 1px 0 rgba(255, 234, 184, .32), 0 1.5px 3.5px rgba(18, 14, 12, .26); }
      #${accountUsageId} .codey-usage-value { display: block; grid-area: 1 / 2 / 3 / 3; align-self: center; color: var(--codey-usage-accent); font-family: "Codey Chakra Petch", "DIN Alternate", "Bahnschrift", monospace; font-size: 27px; font-variant-numeric: tabular-nums; font-weight: 700; letter-spacing: -.01em; line-height: 1; white-space: nowrap; }
      #${accountUsageId} .codey-usage-unit { margin-inline-start: 1.5px; font-size: .56em; font-weight: 700; letter-spacing: 0; opacity: .78; }
      #${accountUsageId} .codey-usage-meter { display: block; box-sizing: border-box; width: 100%; height: 3px; min-height: 3px; max-height: 3px; margin-top: 6px; overflow: hidden; border-radius: 999px; background: var(--codey-usage-track); contain: size; line-height: 0; }
      #${accountUsageId} .codey-usage-meter > span { display: block; box-sizing: border-box; width: 100%; height: 100%; border-radius: inherit; background: var(--codey-usage-accent); transform: scaleX(var(--codey-usage-remaining)); transform-origin: left center; transition: transform .25s ease-out; }
      #${accountUsageId} .codey-usage-reset { display: block; grid-area: 2 / 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; color: var(--codey-usage-muted); font-size: 11px; font-variant-numeric: tabular-nums; font-weight: 450; line-height: 1.3; white-space: nowrap; }
      #${accountUsageId} [data-tone="normal"] { --codey-usage-accent: light-dark(#2e6be6, #6ba4ff); --codey-usage-accent-bg: light-dark(rgba(46, 107, 230, .11), rgba(107, 164, 255, .18)); }
      #${accountUsageId} [data-tone="warning"] { --codey-usage-accent: light-dark(#c87600, #f5b34c); --codey-usage-accent-bg: light-dark(rgba(200, 118, 0, .13), rgba(245, 179, 76, .20)); }
      #${accountUsageId} [data-tone="critical"] { --codey-usage-accent: light-dark(#dc3545, #ff6b78); --codey-usage-accent-bg: light-dark(rgba(220, 53, 69, .13), rgba(255, 107, 120, .20)); }
      #${accountUsageId} .codey-usage-details { position: absolute; z-index: 2; right: 8px; bottom: calc(100% + 7px); left: 8px; box-sizing: border-box; min-width: 0; padding: 14px 15px 15px; border: 0; border-radius: 14px; background: light-dark(#ffffff, #222226); box-shadow: 0 18px 44px -10px light-dark(rgba(20, 40, 70, .2), rgba(0, 0, 0, .6)), 0 4px 14px -4px light-dark(rgba(20, 40, 70, .1), rgba(0, 0, 0, .4)); color: var(--codey-usage-ink); opacity: 0; pointer-events: none; transform: translateY(6px) scale(.97); transition: opacity .2s cubic-bezier(.16, 1, .3, 1), transform .2s cubic-bezier(.16, 1, .3, 1), visibility .2s cubic-bezier(.16, 1, .3, 1); visibility: hidden; }
      #${accountUsageId}:hover .codey-usage-details, #${accountUsageId}:focus-visible .codey-usage-details { opacity: 1; transform: translateY(0) scale(1); visibility: visible; pointer-events: auto; }
      #${accountUsageId} .codey-usage-details::after { content: ""; position: absolute; inset: 100% 0 auto; height: 9px; }
      #${accountUsageId}:focus-visible { outline: 2px solid color-mix(in srgb, #0a84ff 72%, transparent); outline-offset: -2px; }
      #${accountUsageId} .codey-usage-details-heading { position: relative; z-index: 1; display: flex; min-width: 0; align-items: center; justify-content: space-between; gap: 8px; padding-bottom: 11px; }
      #${accountUsageId} .codey-usage-details-title { font-size: 12px; font-weight: 650; letter-spacing: -.01em; }
      #${accountUsageId} .codey-usage-details-updated { margin-inline-start: auto; color: var(--codey-usage-muted); font-size: 9.5px; font-variant-numeric: tabular-nums; white-space: nowrap; }
      #${accountUsageId} .codey-usage-details-notice { position: relative; z-index: 1; margin-bottom: 11px; border-radius: 8px; padding: 6px 8.5px; background: var(--codey-usage-accent-bg); color: var(--codey-usage-accent); font-size: 10.5px; font-weight: 550; line-height: 1.4; overflow-wrap: anywhere; }
      #${accountUsageId} .codey-usage-details-list { position: relative; z-index: 1; display: grid; min-width: 0; gap: 12px; }
      #${accountUsageId} .codey-usage-detail-row { position: relative; padding-block-start: 11px; border-block-start: 1px solid var(--codey-usage-line); }
      #${accountUsageId} .codey-usage-detail-main, #${accountUsageId} .codey-usage-detail-meta { display: flex; min-width: 0; align-items: center; justify-content: space-between; gap: 8px; }
      #${accountUsageId} .codey-usage-detail-label { overflow: hidden; font-size: 11.5px; font-weight: 600; text-overflow: ellipsis; white-space: nowrap; }
      #${accountUsageId} .codey-usage-detail-value { margin-inline-start: auto; font-size: 13px; font-variant-numeric: tabular-nums; font-weight: 650; white-space: nowrap; }
      #${accountUsageId} .codey-usage-detail-row[data-tone] .codey-usage-detail-value { padding: 1.5px 8px; border-radius: 999px; border: 1px solid color-mix(in srgb, var(--codey-usage-accent) 30%, transparent); background: linear-gradient(180deg, light-dark(rgba(255, 255, 255, .35), rgba(255, 255, 255, .12)) 0%, transparent 100%), var(--codey-usage-accent-bg); color: var(--codey-usage-accent); font-size: 10.5px; font-weight: 650; box-shadow: inset 0 1px 0.5px light-dark(rgba(255, 255, 255, .7), rgba(255, 255, 255, .25)), 0 1px 3px light-dark(rgba(0, 0, 0, .05), rgba(0, 0, 0, .2)); }
      #${accountUsageId} .codey-usage-detail-row .codey-usage-meter { height: 5px; min-height: 5px; max-height: 5px; border-radius: 999px; background: var(--codey-usage-track); }
      #${accountUsageId} .codey-usage-detail-reset { flex: 0 1 auto; margin-inline-start: auto; overflow: hidden; color: color-mix(in srgb, var(--codey-usage-ink) 78%, transparent); font-size: 11px; font-variant-numeric: tabular-nums; font-weight: 550; text-overflow: ellipsis; white-space: nowrap; }
      #${accountUsageId} .codey-usage-detail-gauge { display: flex; min-width: 0; align-items: center; justify-content: space-between; gap: 14px; margin-top: 7px; }
      #${accountUsageId} .codey-usage-detail-gauge .codey-usage-meter { flex: 0 1 74%; min-width: 0; margin-top: 0; }
      #${accountUsageId} .codey-usage-detail-percent { flex: 0 0 auto; min-width: 4ch; color: var(--codey-usage-accent); font-family: "Codey Chakra Petch", "DIN Alternate", "Bahnschrift", monospace; font-size: 19px; font-variant-numeric: tabular-nums; font-weight: 700; line-height: 1; text-align: right; white-space: nowrap; }
      #${accountUsageId} .codey-usage-detail-meta { flex-wrap: wrap; margin-top: 6px; gap: 3px 8px; color: color-mix(in srgb, var(--codey-usage-ink) 66%, transparent); font-size: 10.5px; font-variant-numeric: tabular-nums; line-height: 1.35; }
      #${accountUsageId} .codey-usage-detail-meta span { white-space: nowrap; }
      #${accountUsageId} .codey-usage-detail-meta span + span { margin-inline-start: auto; }
      #${accountUsageId} .codey-usage-detail-meta .is-expiring { color: var(--codey-usage-accent); font-weight: 600; }
      #${accountUsageId} .codey-usage-credit-dot { flex: 0 0 auto; width: 6px; height: 6px; margin-inline-start: -2px; border-radius: 999px; background: currentColor; color: light-dark(#d70015, #ff453a); animation: codey-usage-breathe 1.6s ease-in-out infinite; }
      @keyframes codey-usage-breathe { 0%, 100% { opacity: .3; transform: scale(.72); box-shadow: 0 0 0 0 rgba(255, 59, 48, .5); } 50% { opacity: 1; transform: scale(1); box-shadow: 0 0 0 5px rgba(255, 59, 48, .06); } }
      @container (max-width: 260px) {
        #${accountUsageId}[data-window-count="2"] .codey-usage-list { column-gap: 10px; }
        #${accountUsageId}[data-window-count="2"] .codey-usage-segment { column-gap: 4px; }
        #${accountUsageId}[data-window-count="2"] .codey-usage-segment + .codey-usage-segment { padding-inline-start: 10px; }
        #${accountUsageId}[data-window-count="2"] .codey-usage-value { font-size: 23px; }
        #${accountUsageId}[data-window-count="2"] .codey-usage-reset { font-size: 10.5px; }
      }
      :root[data-reduced-motion="true"] { ${reducedMotion} }
      @media (prefers-reduced-motion: reduce) { ${reducedMotion} }
    `;
    document.documentElement.appendChild(style);
  };

  const hasDetectedUpdate = () =>
    window.__codeyUpdateAvailability?.updateAvailable === true;

  const dispatchUpdateAvailability = () => {
    if (
      typeof window.dispatchEvent !== "function"
      || typeof CustomEvent !== "function"
    ) return;
    window.dispatchEvent(new CustomEvent(updateAvailableEvent, {
      detail: hasDetectedUpdate() ? window.__codeyUpdateAvailability : null,
    }));
  };

  const applyUpdateBadge = (button = document.getElementById(buttonId)) => {
    if (!(button instanceof HTMLElement)) return;
    button.setAttribute("data-codey-runtime-state", runtimeHealthState);
    if (hasDetectedUpdate()) {
      button.setAttribute("data-codey-update-available", "true");
    } else {
      button.removeAttribute?.("data-codey-update-available");
    }
    if (runtimeHealthState === "unavailable") {
      const detail = runtimeHealthMessage || "Codey 后端未响应";
      const updateLabel = hasDetectedUpdate() ? "，另有可用更新" : "";
      button.setAttribute(
        "aria-label",
        `Codey 连接中断，点击查看处理提示${updateLabel}`,
      );
      button.title = `Codey 连接中断：${detail}（点击查看处理提示）${updateLabel}`;
      return;
    }
    if (hasDetectedUpdate()) {
      button.setAttribute("aria-label", "打开 Codey 配置，有可用更新");
      button.title = "打开 Codey 配置（发现新版本）";
    } else {
      button.setAttribute("aria-label", "打开 Codey 配置");
      button.title = "打开 Codey 配置";
    }
  };

  const runtimeHealthSnapshot = () => ({
    state: runtimeHealthState,
    message: runtimeHealthMessage,
    observedAt: runtimeHealthObservedAt,
    consecutiveFailures: runtimeHealthFailures,
  });

  const setRuntimeHealthState = (state, message = "") => {
    const nextState = state === "healthy" || state === "unavailable"
      ? state
      : "checking";
    const nextMessage = String(message || "").slice(0, 160);
    const changed = runtimeHealthState !== nextState || runtimeHealthMessage !== nextMessage;
    runtimeHealthState = nextState;
    runtimeHealthMessage = nextMessage;
    runtimeHealthObservedAt = Date.now();
    window.__codeyRuntimeHealth = runtimeHealthSnapshot();
    if (changed) applyUpdateBadge();
    if (
      changed
      && typeof window.dispatchEvent === "function"
      && typeof CustomEvent === "function"
    ) {
      window.dispatchEvent(new CustomEvent(runtimeHealthEvent, {
        detail: window.__codeyRuntimeHealth,
      }));
    }
    return window.__codeyRuntimeHealth;
  };

  const setUpdateAvailability = (result, { dispatch = true } = {}) => {
    window.__codeyUpdateAvailability = codeyUpdatePolicy !== "off" && (codeyUpdatePolicy !== "stable" || !result?.latestVersion?.includes("-")) && result?.updateAvailable === true
      ? result
      : null;
    applyUpdateBadge();
    if (hasDetectedUpdate()) {
      window.clearTimeout(updateCheckTimer);
      updateCheckTimer = 0;
    }
    if (dispatch) dispatchUpdateAvailability();
  };

  const withTimeout = (
    promise,
    timeoutMs,
    message = "检查更新超时",
  ) => new Promise((resolve, reject) => {
    const timer = window.setTimeout(
      () => reject(new Error(message)),
      timeoutMs,
    );
    Promise.resolve(promise).then(
      (value) => {
        window.clearTimeout(timer);
        resolve(value);
      },
      (error) => {
        window.clearTimeout(timer);
        reject(error);
      },
    );
  });

  const scheduleRuntimeHealthCheck = (delayMs = runtimeHealthCheckIntervalMs) => {
    window.clearTimeout(runtimeHealthTimer);
    runtimeHealthTimer = 0;
    if (document.visibilityState === "hidden") return;
    runtimeHealthTimer = window.setTimeout(() => {
      runtimeHealthTimer = 0;
      void checkRuntimeHealth();
    }, delayMs);
  };

  const checkRuntimeHealth = async () => {
    if (document.visibilityState === "hidden") {
      scheduleRuntimeHealthCheck();
      return runtimeHealthSnapshot();
    }
    // 并发调用共用同一次检查：点击入口要等到这次的结论，不能拿旧快照。
    runtimeHealthCheckPromise ||= runRuntimeHealthCheck().finally(() => {
      runtimeHealthCheckPromise = null;
    });
    return runtimeHealthCheckPromise;
  };

  const runRuntimeHealthCheck = async () => {
    let inconclusive = false;
    const observedAt = Date.now();
    const observedGap = runtimeHealthLastCheckAt > 0
      ? observedAt - runtimeHealthLastCheckAt
      : 0;
    runtimeHealthLastCheckAt = observedAt;
    if (observedGap >= runtimeHealthResumeGapMs) {
      // 页面和后端被系统一起冻结，唤醒后 Codey 需要时间重新建立与
      // Codex 的连接。恢复前记录的失败不代表当前状态，直接丢弃。
      runtimeHealthResumeGraceUntil = observedAt + runtimeHealthResumeGraceMs;
      runtimeHealthFailures = 0;
    }
    const resuming = observedAt < runtimeHealthResumeGraceUntil;
    const checkTimeoutMs = resuming
      ? runtimeHealthResumeTimeoutMs
      : runtimeHealthCheckTimeoutMs;
    const failureThreshold = resuming
      ? runtimeHealthResumeFailureThreshold
      : runtimeHealthFailureThreshold;
    try {
      if (typeof window.__codexSessionDeleteBridge !== "function") {
        runtimeHealthFailures = failureThreshold;
        return setRuntimeHealthState("unavailable", "Codey bridge 不可用");
      }
      const result = await withTimeout(
        callBridge(backendHealthPath, {}, { timeoutMs: checkTimeoutMs }),
        checkTimeoutMs + 250,
        "Codey 后端健康检查超时",
      );
      if (result?.status === "ok") {
        runtimeHealthFailures = 0;
        return setRuntimeHealthState("healthy");
      }
      const error = new Error(result?.message || "Codey 后端未响应");
      error.code = result?.code || "backend_unavailable";
      throw error;
    } catch (error) {
      const immediate = error?.code === "bridge_unavailable";
      // 看门狗重建桥接时，上一代未完成的调用以 bridge_reinstalled 结束，
      // 说明后端正在恢复；页面卡顿时超时同样不反映后端状态。两者都不计失败。
      inconclusive = !immediate && (
        error?.code === "bridge_reinstalled"
        || Date.now() - observedAt > checkTimeoutMs + runtimeHealthStallToleranceMs
      );
      if (inconclusive) return runtimeHealthSnapshot();
      runtimeHealthFailures += 1;
      if (immediate) runtimeHealthFailures = failureThreshold;
      if (runtimeHealthFailures >= failureThreshold) {
        return setRuntimeHealthState("unavailable", "Codey 后端未响应");
      }
      return setRuntimeHealthState("checking", "正在确认 Codey 进程状态");
    } finally {
      let nextDelay = runtimeHealthCheckIntervalMs;
      if (runtimeHealthState === "unavailable") nextDelay = runtimeHealthUnavailableRetryMs;
      if (inconclusive || (runtimeHealthFailures > 0 && runtimeHealthFailures < failureThreshold)) {
        nextDelay = runtimeHealthFailureRetryMs;
      }
      scheduleRuntimeHealthCheck(nextDelay);
    }
  };

  const setAutomaticUpdateChecks = (policy) => {
    if (codeyUpdatePolicy === policy) return;
    const previous = codeyUpdatePolicy;
    codeyUpdatePolicy = policy;
    if (previous !== null) setUpdateAvailability(null);
    updateCheckGeneration += 1;
    window.clearTimeout(updateCheckTimer);
    updateCheckTimer = 0;
  };

  const scheduleUpdateCheck = (delayMs = updateCheckIntervalMs) => {
    window.clearTimeout(updateCheckTimer);
    updateCheckTimer = 0;
    if (codeyUpdatePolicy === "off" || hasDetectedUpdate()) return;
    updateCheckTimer = window.setTimeout(() => {
      updateCheckTimer = 0;
      // 尚未读取到设置时先重试状态查询，避免关闭后仍发起更新请求。
      if (codeyUpdatePolicy === null) void hydrateUpdateAvailability();
      else void checkForUpdatesSilently();
    }, delayMs);
  };

  const checkForUpdatesSilently = async () => {
    if (!["stable", "experimental"].includes(codeyUpdatePolicy) || updateCheckInFlight || hasDetectedUpdate()) return;
    updateCheckInFlight = true;
    const generation = updateCheckGeneration;
    try {
      const result = await withTimeout(
        callBridge(updateCheckPath, {}, { timeoutMs: updateCheckTimeoutMs }),
        updateCheckTimeoutMs,
      );
      if (!["stable", "experimental"].includes(codeyUpdatePolicy) || generation !== updateCheckGeneration) return;
      if (result?.status !== "failed" && result?.updateAvailable === true) {
        setUpdateAvailability(result);
        return;
      }
    } catch {
      // 更新地址不可达或检查超时时直接跳过，不阻塞 Codex 页面。
    } finally {
      updateCheckInFlight = false;
      if (!hasDetectedUpdate()) scheduleUpdateCheck();
    }
  };

  const hydrateUpdateAvailability = async () => {
    const generation = updateCheckGeneration;
    let hydratedStatus = false;
    try {
      const status = await withTimeout(
        callBridge(backendStatusPath, {}, { timeoutMs: updateCheckTimeoutMs }),
        updateCheckTimeoutMs,
        "读取更新状态超时",
      );
      if (generation !== updateCheckGeneration || !status || status.status === "failed") return;
      hydratedStatus = true;
      setAutomaticUpdateChecks(status.codeyUpdatePolicy ?? (status.autoCheckCodeyUpdates === false ? "off" : "stable"));
      setUpdateAvailability(status?.availableUpdate || null);
    } catch {
      if (generation === updateCheckGeneration) setUpdateAvailability(null);
    } finally {
      if (!hydratedStatus && generation !== updateCheckGeneration) return;
      if (!hasDetectedUpdate()) {
        scheduleUpdateCheck(
          hydratedStatus && ["stable", "experimental"].includes(codeyUpdatePolicy)
            ? 0
            : updateCheckIntervalMs,
        );
      }
    }
  };

  const accountUsageWindowKind = (window) => {
    const minutes = Number(window?.windowMinutes);
    if (!Number.isFinite(minutes) || !Number.isFinite(Number(window?.usedPercent))) {
      return null;
    }
    if (minutes >= 6 * 24 * 60 && minutes <= 8 * 24 * 60) return "weekly";
    if (minutes >= 270 && minutes <= 330) return "five-hour";
    return null;
  };

  const normalizeAppServerUsageWindow = (window) => {
    if (typeof window?.usedPercent !== "number" || typeof window?.windowDurationMins !== "number") return null;
    const usedPercent = Number(window?.usedPercent);
    const windowMinutes = Number(window?.windowDurationMins);
    if (!Number.isFinite(usedPercent) || !Number.isFinite(windowMinutes) || windowMinutes <= 0) {
      return null;
    }
    const resetsAtValue = Number(window?.resetsAt);
    const resetsAt = Number.isFinite(resetsAtValue) && resetsAtValue > 0
      ? Math.round(resetsAtValue > 10_000_000_000 ? resetsAtValue / 1000 : resetsAtValue)
      : undefined;
    return {
      usedPercent: Math.max(0, Math.min(100, usedPercent)),
      windowMinutes: Math.max(1, Math.round(windowMinutes)),
      ...(resetsAt ? { resetsAt } : {}),
    };
  };

  const normalizeAppServerAccountUsage = (response) => {
    const unavailable = { status: "unavailable", code: "codex_usage_incompatible", message: "当前 Codex 暂时无法提供额度信息" };
    const payload = response?.result && typeof response.result === "object"
      ? response.result
      : response;
    if (!payload || typeof payload !== "object") {
      return unavailable;
    }
    // 账号摘要优先读取 rateLimitsByLimitId.codex，再回退通用 rateLimits，不合并模型专属桶。
    const buckets = [];
    const codexBucket = payload.rateLimitsByLimitId?.codex;
    if (codexBucket && typeof codexBucket === "object") {
      buckets.push(codexBucket);
    }
    if (
      payload.rateLimits
      && typeof payload.rateLimits === "object"
      && (
        payload.rateLimits.limitId == null
        || payload.rateLimits.limitId === "codex"
      )
    ) {
      buckets.push(payload.rateLimits);
    }
    const windowsByKind = new Map();
    for (const bucket of buckets) {
      for (const rawWindow of [bucket.primary, bucket.secondary]) {
        const window = normalizeAppServerUsageWindow(rawWindow);
        const kind = accountUsageWindowKind(window);
        if (kind && !windowsByKind.has(kind)) windowsByKind.set(kind, window);
      }
    }
    const primary = windowsByKind.get("weekly") || windowsByKind.get("five-hour") || null;
    const secondary = primary === windowsByKind.get("weekly")
      ? windowsByKind.get("five-hour") || null
      : windowsByKind.get("weekly") || null;
    const rawCredits = buckets.find((bucket) => bucket.credits)?.credits || payload.credits || null;
    const credits = rawCredits && typeof rawCredits === "object"
      && (rawCredits.unlimited === true || (rawCredits.hasCredits === true
        && (typeof rawCredits.balance === "number"
          || (typeof rawCredits.balance === "string" && rawCredits.balance.trim() !== ""))
        && Number.isFinite(Number(rawCredits.balance))))
      ? rawCredits : null;
    if (!primary && !secondary && !credits) {
      return unavailable;
    }
    const planType = buckets
      .map((bucket) => bucket.planType)
      .find((value) => typeof value === "string" && value.trim())
      || (typeof payload.planType === "string" ? payload.planType : undefined);
    return {
      status: "ok",
      ...(planType ? { planType } : {}),
      ...(primary ? { primary } : {}),
      ...(secondary ? { secondary } : {}),
      ...(credits ? { credits } : {}),
      fetchedAt: Math.floor(Date.now() / 1000),
    };
  };

  const escapeAccountUsageText = (value) => String(value ?? "")
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#039;");

  const accountUsageWindowLabel = (window) => {
    const kind = accountUsageWindowKind(window);
    if (kind === "weekly") return "周额度";
    if (kind === "five-hour") return "5 小时额度";
    const minutes = Math.max(1, Math.round(Number(window?.windowMinutes) || 0));
    if (minutes % (24 * 60) === 0) return `${minutes / (24 * 60)} 天额度`;
    if (minutes % 60 === 0) return `${minutes / 60} 小时额度`;
    return `${minutes} 分钟额度`;
  };

  const accountUsagePlanLabel = (planType) => {
    const raw = String(planType || "").trim();
    if (!raw) return "";
    const normalized = raw.toLowerCase();
    if (normalized === "prolite") return "Pro 100";
    if (normalized === "pro") return "Pro 200";
    if (normalized === "promax") return "Pro 500";
    const compact = normalized.replace(/[\s_$-]+/g, "");
    if (compact === "pro100") return "Pro 100";
    if (compact === "pro200") return "Pro 200";
    if (compact === "pro500") return "Pro 500";
    if (compact === "5x" || compact === "pro5x") return "Pro 5x";
    if (compact === "pro20x") return "Pro 20x";
    if (normalized === "plus") return "Plus";
    if (normalized === "free") return "Free";
    return raw;
  };

  const accountUsageResetLabel = (resetsAt) => {
    const timestamp = Number(resetsAt);
    if (!Number.isFinite(timestamp) || timestamp <= 0) return "";
    const remainingMinutes = Math.max(
      0,
      Math.ceil((timestamp * 1000 - Date.now()) / 60_000),
    );
    if (remainingMinutes < 60) return `${remainingMinutes} 分钟后重置`;
    if (remainingMinutes < 24 * 60) {
      const hours = Math.floor(remainingMinutes / 60);
      const minutes = remainingMinutes % 60;
      return minutes ? `${hours} 小时 ${minutes} 分钟后重置` : `${hours} 小时后重置`;
    }
    const days = Math.floor(remainingMinutes / (24 * 60));
    const hours = Math.floor((remainingMinutes % (24 * 60)) / 60);
    return hours ? `${days} 天 ${hours} 小时后重置` : `${days} 天后重置`;
  };

  const accountUsageDayTimeLabel = (resetsAt, calendarDate = false) => {
    const timestamp = Number(resetsAt);
    if (!Number.isFinite(timestamp) || timestamp <= 0) return "";
    const resetAt = new Date(timestamp * 1000);
    if (Number.isNaN(resetAt.getTime())) return "";
    const now = new Date();
    const startOfToday = new Date(
      now.getFullYear(),
      now.getMonth(),
      now.getDate(),
    ).getTime();
    const startOfResetDay = new Date(
      resetAt.getFullYear(),
      resetAt.getMonth(),
      resetAt.getDate(),
    ).getTime();
    const dayOffset = Math.round(
      (startOfResetDay - startOfToday) / (24 * 60 * 60 * 1000),
    );
    const time = resetAt.toLocaleTimeString("zh-CN", {
      hour: "2-digit",
      minute: "2-digit",
      hour12: false,
    });
    if (!calendarDate && dayOffset === 0) return `今天 ${time}`;
    if (!calendarDate && dayOffset === 1) return `明天 ${time}`;
    return `${resetAt.getMonth() + 1}月${resetAt.getDate()}日 ${time}`;
  };

  const accountUsageResetTimeLabel = (resetsAt) => {
    const label = accountUsageDayTimeLabel(resetsAt);
    return label ? `${label} 重置` : "";
  };

  // Codex 把侧边栏底部内容收进贴底的绝对定位 footer 容器或文档流 shrink-0 尾槽后，
  // 容器内容由 Codex 自己渲染，可能暂时为空，所以不能再要求它一定含控件。
  const visibleMountRect = (element) => {
    if (!(element instanceof HTMLElement)) return null;
    const style = window.getComputedStyle(element);
    if (!style || style.display === "none" || style.visibility === "hidden") return null;
    const rect = element.getBoundingClientRect();
    return rect && rect.width > 0 && rect.height > 0 ? rect : null;
  };

  const sidebarFooterSlot = (element) => {
    const style = window.getComputedStyle(element);
    if (!style || style.display === "none" || style.visibility === "hidden") return false;
    if (!(element.getBoundingClientRect()?.width > 0)) return false;
    return (style.position === "absolute" && style.bottom === "0px")
      || (
        (style.flexShrink === "0" || element.classList?.contains?.("shrink-0"))
        && Boolean(element.closest?.("[data-sidebar-navigation-root]"))
      );
  };

  const findAccountUsageMount = () => {
    const seenNavigations = new Set();
    for (const anchor of queryWithin(document, sidebarSelector)) {
      const navigation = anchor.matches?.("nav") ? anchor : anchor.closest?.("nav");
      if (!(navigation instanceof HTMLElement) || seenNavigations.has(navigation)) continue;
      seenNavigations.add(navigation);
      if (!visibleMountRect(navigation)) continue;
      let sidebarRoot = navigation.parentElement;
      while (
        sidebarRoot instanceof HTMLElement
        && (sidebarRoot.children?.length || 0) <= 1
        && sidebarRoot.parentElement instanceof HTMLElement
        && !sidebarRoot.hasAttribute?.("data-sidebar-navigation-root")
      ) {
        sidebarRoot = sidebarRoot.parentElement;
      }
      if (!(sidebarRoot instanceof HTMLElement)) continue;
      const siblings = Array.from(sidebarRoot.children || []);
      const navigationIndex = siblings.findIndex(
        (child) => child === navigation || child.contains?.(navigation),
      );
      if (navigationIndex < 0) continue;
      const trailing = siblings
        .slice(navigationIndex + 1)
        .filter((target) => target instanceof HTMLElement && target.id !== accountUsageId);
      // 老布局的 footer 自带账号控件，新布局只剩 Codex 的贴底容器或文档流尾槽；
      // 两者都接受，一律插到容器内最后一个子元素之前，让 Codex 的测量继续覆盖额度块。
      const target = trailing.find((candidate) => (candidate.querySelectorAll?.("button, [role=button], a[href]")?.length || 0) > 0)
        || trailing.find(sidebarFooterSlot);
      if (!target) continue;
      const before = Array.from(target.children || [])
        .reverse()
        .find((child) => child instanceof HTMLElement && child.id !== accountUsageId) || null;
      return { target, before };
    }
    return null;
  };

  const mountedAccountUsageIsUsable = (usage) => {
    if (!(usage instanceof HTMLElement) || usage.isConnected !== true) return false;
    const host = usage.parentElement;
    return host instanceof HTMLElement
      && host.getAttribute("data-codey-usage-host") === "true"
      && usage.nextElementSibling === usage.__codeyUsageAnchor
      && (usage.__codeyUsageAnchor !== null || usage.previousElementSibling == null);
  };

  const accountUsageTone = (remaining) => remaining <= 20
    ? "critical"
    : remaining <= 40 ? "warning" : remaining <= 70 ? "normal" : "healthy";

  const accountUsageWindowSegment = (window, kind, plan = "", creditDot = false, singleWindow = false) => {
    if (!window || accountUsageWindowKind(window) !== kind) return null;
    const proTier = /^Pro (100|200|500)$/.exec(plan)?.[1];
    const remaining = Math.max(0, Math.min(100, 100 - Number(window.usedPercent)));
    const roundedRemaining = Math.round(remaining);
    const ariaLabel = kind === "weekly" ? "周额度" : "5 小时额度";
    const label = kind === "weekly" ? "每周" : "5 小时";
    const reset = accountUsageResetLabel(window.resetsAt);
    const dayTime = accountUsageDayTimeLabel(window.resetsAt, singleWindow);
    const resetTime = singleWindow
      ? dayTime && `${dayTime} 重置`
      : dayTime.replace(/^(\d+)月(\d+)日/, "$1/$2");
    const tone = accountUsageTone(roundedRemaining);
    return {
      aria: `${ariaLabel}剩余 ${roundedRemaining}%${reset ? `，${reset}` : ""}`,
      html: `
        <span class="codey-usage-segment" data-window="${kind}" data-tone="${tone}"${singleWindow ? ` style="--codey-usage-remaining:${remaining / 100}"` : ""}>
          <span class="codey-usage-overview">
            ${creditDot ? `<span class="codey-usage-credit-dot" aria-hidden="true"></span>` : ""}
            ${plan ? `<span class="codey-usage-plan-tag"${plan === "Plus" ? ' data-plan="plus"' : ""}${proTier ? ` data-pro-tier="${proTier}"` : ""}>${escapeAccountUsageText(plan)}</span>` : ""}
            <span class="codey-usage-window-label">${label}</span>
          </span>
          <span class="codey-usage-value">${roundedRemaining}<span class="codey-usage-unit">%</span></span>
          ${singleWindow ? `<span class="codey-usage-meter" aria-hidden="true"><span></span></span>` : ""}
          ${resetTime ? `<span class="codey-usage-reset">${resetTime}</span>` : ""}
        </span>
      `,
    };
  };

  const accountUsageSegments = (result, creditExpiring = false) => {
    const windowsByKind = new Map();
    for (const window of [result?.primary, result?.secondary]) {
      const kind = accountUsageWindowKind(window);
      if (kind && !windowsByKind.has(kind)) windowsByKind.set(kind, window);
    }
    const plan = accountUsagePlanLabel(result?.planType);
    return ["weekly", "five-hour"]
      .filter((kind) => windowsByKind.has(kind))
      .map((kind, index) => accountUsageWindowSegment(
        windowsByKind.get(kind),
        kind,
        index === 0 ? plan : "",
        index === 0 && creditExpiring,
        windowsByKind.size === 1 && kind === "weekly",
      ));
  };

  const accountUsageDetailWindow = (window) => {
    if (!window || !Number.isFinite(Number(window.usedPercent))) return "";
    const used = Math.max(0, Math.min(100, Number(window.usedPercent)));
    const remaining = Math.max(0, Math.min(100, 100 - used));
    const reset = accountUsageResetTimeLabel(window.resetsAt);
    return `
      <div class="codey-usage-detail-row" data-tone="${accountUsageTone(Math.round(remaining))}" style="--codey-usage-remaining:${remaining / 100}">
        <div class="codey-usage-detail-main">
          <span class="codey-usage-detail-label">${escapeAccountUsageText(accountUsageWindowLabel(window))}</span>
          ${reset ? `<span class="codey-usage-detail-reset">${escapeAccountUsageText(reset)}</span>` : ""}
        </div>
        <div class="codey-usage-detail-gauge">
          <span class="codey-usage-meter" aria-hidden="true"><span></span></span>
          <span class="codey-usage-detail-percent">${Math.round(remaining)}%</span>
        </div>
      </div>
    `;
  };

  const accountUsageCreditsDetail = (credits) => {
    if (!credits) return "";
    const numeric = Number(credits.balance);
    const explicitBalance = credits.balance !== undefined && credits.balance !== null
      && credits.balance !== "" && Number.isFinite(numeric);
    // 余额为零时不占行：显式 0 直接隐藏；无余额字段时按 hasCredits 兜底。
    if (!credits.unlimited && explicitBalance && numeric <= 0) return "";
    if (!credits.unlimited && !explicitBalance && !credits.hasCredits) return "";
    const balance = credits.unlimited
      ? "不限"
      : explicitBalance
        ? String(credits.balance).replace(/(\.\d*?)0+$/, "$1").replace(/\.$/, "")
        : "可用";
    return `
      <div class="codey-usage-detail-row">
        <div class="codey-usage-detail-main">
          <span class="codey-usage-detail-label">Credits 余额</span>
          <span class="codey-usage-detail-value">${escapeAccountUsageText(balance)}</span>
        </div>
      </div>
    `;
  };

  // 充值卡在最近一次过期 18 小时内进入预警：详情行转红色并加呼吸灯，
  // 侧栏摘要也亮一颗红点。
  const accountUsageResetExpiring = (resetCredits) => {
    if (!(Number(resetCredits?.availableCount) > 0)) return false;
    const expiresAt = Number(resetCredits?.nextExpiresAt) * 1000;
    const now = Date.now();
    return Number.isFinite(expiresAt) && expiresAt > now && expiresAt - now <= 18 * 60 * 60 * 1000;
  };

  const accountUsageResetCreditsDetail = (resetCredits) => {
    const count = Number(resetCredits?.availableCount);
    if (!Number.isFinite(count) || count <= 0) return "";
    const expiry = accountUsageDayTimeLabel(resetCredits.nextExpiresAt);
    const expiring = accountUsageResetExpiring(resetCredits);
    return `
      <div class="codey-usage-detail-row"${expiring ? ' data-tone="critical"' : ""}>
        <div class="codey-usage-detail-main">
          <span class="codey-usage-detail-label">剩余重置次数</span>
          ${expiring ? `<span class="codey-usage-credit-dot" aria-hidden="true"></span>` : ""}
          <span class="codey-usage-detail-value">${Math.max(0, Math.round(count))} 次</span>
        </div>
        ${expiry ? `<div class="codey-usage-detail-meta"><span${expiring ? ' class="is-expiring"' : ""}>最近 ${escapeAccountUsageText(expiry)} 过期</span></div>` : ""}
      </div>
    `;
  };

  const defaultAccountUsageStaleMessage = "官方账号额度暂时无法更新，当前显示上次获取结果";
  const credentialRejectedAccountUsageStaleMessage = "官方账号凭据可能已失效，当前显示上次获取结果";

  const isAccountUsageCredentialRejected = (reason) => (
    reason === "credential_rejected"
    || reason === "official_account_credential_rejected"
    || reason === "official_account_invalid"
  );

  const accountUsageStaleMessage = (result) => {
    if (!result?.stale) return "";
    const raw = String(result?.message || "").trim();
    if (isAccountUsageCredentialRejected(result?.reason)) {
      if (!raw) return credentialRejectedAccountUsageStaleMessage;
      return /凭据|登录|失效|授权/.test(raw)
        ? raw
        : `官方账号凭据可能已失效；${raw}`;
    }
    return raw || defaultAccountUsageStaleMessage;
  };

  const accountUsageFetchedLabel = (fetchedAt) => {
    const timestamp = Number(fetchedAt);
    if (!Number.isFinite(timestamp) || timestamp <= 0) return "";
    const fetched = new Date(timestamp * 1000);
    if (Number.isNaN(fetched.getTime())) return "";
    return `更新于 ${fetched.toLocaleTimeString("zh-CN", {
      hour: "2-digit",
      minute: "2-digit",
      hour12: false,
    })}`;
  };

  const accountUsageDetailsMarkup = (result) => {
    const rows = [
      accountUsageDetailWindow(result?.primary),
      accountUsageDetailWindow(result?.secondary),
      accountUsageCreditsDetail(result?.credits),
      accountUsageResetCreditsDetail(result?.resetCredits),
    ].filter(Boolean);
    const fetched = accountUsageFetchedLabel(result?.fetchedAt);
    const staleNotice = accountUsageStaleMessage(result);
    if (!rows.length && !fetched && !staleNotice) return "";
    const staleTone = isAccountUsageCredentialRejected(result?.reason) ? "critical" : "warning";
    return `
      <div id="codey-account-usage-details" class="codey-usage-details" role="tooltip">
        <div class="codey-usage-details-heading">
          <span class="codey-usage-details-title">额度详情</span>
          ${fetched ? `<span class="codey-usage-details-updated">${escapeAccountUsageText(fetched)}</span>` : ""}
        </div>
        ${staleNotice ? `<div class="codey-usage-details-notice" data-tone="${staleTone}">${escapeAccountUsageText(staleNotice)}</div>` : ""}
        <div class="codey-usage-details-list">${rows.join("")}</div>
      </div>
    `;
  };

  const removeAccountUsage = () => {
    const usage = document.getElementById(accountUsageId);
    if (usage) {
      usage.__codeyLastUsageHtml = "";
      usage.__codeyUsageAnchor = null;
    }
    usage?.remove?.();
    document.querySelectorAll?.("[data-codey-usage-host]")?.forEach?.((host) => {
      host.removeAttribute?.("data-codey-usage-host");
    });
  };

  const accountUsageMount = () => {
    addStyle();
    let usage = document.getElementById(accountUsageId);
    if (mountedAccountUsageIsUsable(usage)) return usage;
    const mount = findAccountUsageMount();
    if (!mount) {
      usage?.remove?.();
      return null;
    }
    if (!(usage instanceof HTMLElement)) {
      usage = document.createElement("div");
      usage.id = accountUsageId;
      usage.setAttribute("role", "status");
      usage.setAttribute("aria-live", "polite");
      usage.setAttribute("aria-atomic", "true");
      usage.setAttribute("tabindex", "0");
    }
    document.querySelectorAll?.("[data-codey-usage-host]")?.forEach?.((host) => {
      if (host !== mount.target) host.removeAttribute?.("data-codey-usage-host");
    });
    mount.target.setAttribute("data-codey-usage-host", "true");
    if (usage.parentElement !== mount.target || usage.nextElementSibling !== mount.before) {
      mount.target.insertBefore(usage, mount.before);
    }
    usage.__codeyUsageAnchor = mount.before;
    return usage;
  };

  const renderAccountUsage = (result) => {
    if (!result || result.status === "disabled" || result.status === "unavailable") {
      accountUsagePollingEnabled = false;
      window.clearTimeout(accountUsageTimer);
      accountUsageTimer = 0;
      accountUsageLastResult = null;
      removeAccountUsage();
      return;
    }
    accountUsagePollingEnabled = true;
    if (result.status === "error") {
      if (accountUsageLastResult?.status === "ok") {
        const { reason: _previousReason, ...previousSnapshot } = accountUsageLastResult;
        const rawMessage = String(result.message || "").trim();
        result = {
          ...previousSnapshot,
          stale: true,
          message: rawMessage || (
            isAccountUsageCredentialRejected(result.reason)
              ? credentialRejectedAccountUsageStaleMessage
              : defaultAccountUsageStaleMessage
          ),
          ...(result.reason ? { reason: result.reason } : {}),
        };
      } else {
        const usage = accountUsageMount();
        if (!usage) return;
        usage.dataset.codeyState = "error";
        delete usage.dataset.creditExpiring;
        usage.setAttribute("aria-label", "官方账号额度暂不可用");
        usage.removeAttribute?.("aria-describedby");
        const errorTitle = String(result.message || "官方账号额度暂不可用");
        usage.title = errorTitle;
        usage.setAttribute?.("title", errorTitle);
        usage.__codeyLastUsageHtml = "";
        usage.textContent = "额度暂不可用";
        return;
      }
    }
    if (result.status !== "ok") return;

    const isStale = Boolean(result.stale);
    const creditExpiring = accountUsageResetExpiring(result?.resetCredits);
    const segments = accountUsageSegments(result, creditExpiring);
    accountUsageLastResult = result;
    if (!segments.length) {
      removeAccountUsage();
      return;
    }
    const usage = accountUsageMount();
    if (!usage) return;
    const staleAriaSuffix = isStale
      ? (isAccountUsageCredentialRejected(result.reason)
        ? "；账号凭据可能已失效，显示上次结果"
        : "；刷新失败，显示上次结果")
      : "";
    const aria = segments.map((segment) => segment.aria).join("；")
      + (creditExpiring ? "；重置次数即将过期" : "")
      + staleAriaSuffix;
    usage.dataset.codeyState = isStale ? "stale" : "ready";
    usage.dataset.windowCount = String(segments.length);
    if (creditExpiring) usage.dataset.creditExpiring = "true";
    else delete usage.dataset.creditExpiring;
    delete usage.dataset.plan;
    usage.setAttribute("aria-label", aria);
    usage.setAttribute("aria-describedby", "codey-account-usage-details");
    if (isStale) {
      const staleTitle = accountUsageStaleMessage(result);
      usage.title = staleTitle;
      usage.setAttribute?.("title", staleTitle);
    } else {
      usage.title = "";
      usage.removeAttribute?.("title");
    }
    const nextHtml = `
      <div class="codey-usage-list">
        ${segments.map((segment) => segment.html).join("")}
      </div>
      ${accountUsageDetailsMarkup(result)}
    `;
    // 额度未变化时跳过重建，避免每 60 秒的轮询都触发 DOM 重排和 aria-live
    // 重复播报。
    if (usage.__codeyLastUsageHtml !== nextHtml) {
      usage.__codeyLastUsageHtml = nextHtml;
      usage.innerHTML = nextHtml;
    }
  };

  const scheduleAccountUsageCheck = (delayMs = accountUsageRefreshIntervalMs) => {
    window.clearTimeout(accountUsageTimer);
    accountUsageTimer = 0;
    if (!accountUsagePollingEnabled || document.visibilityState === "hidden") return;
    accountUsageTimer = window.setTimeout(() => {
      accountUsageTimer = 0;
      void checkAccountUsage();
    }, delayMs);
  };

  const readAccountUsageFromAppServer = async (backendResult) => {
    const loaded = await loadSessionTools();
    if (!loaded || typeof window.__codeyReadAccountRateLimits !== "function") {
      return { status: "unavailable", code: "codex_usage_incompatible", message: "当前 Codex 暂时无法提供额度信息" };
    }
    const response = await window.__codeyReadAccountRateLimits();
    const snapshot = normalizeAppServerAccountUsage(response);
    if (snapshot.status !== "ok") return snapshot;
    // 同步 Codex 管理的账号额度，让官方账号面板可以复用当前快照。
    if (Number.isSafeInteger(backendResult?.authGeneration)) {
      const stored = await callBridge("/api/store_official_account_usage", {
        authGeneration: backendResult.authGeneration, snapshot,
      }, { timeoutMs: accountUsageTimeoutMs });
      if (stored?.status !== "ok") throw new Error(stored?.message || "同步官方额度失败");
      snapshot.authGeneration = backendResult.authGeneration;
    }
    return snapshot;
  };

  const checkAccountUsage = async () => {
    if (accountUsageCheckInFlight || document.visibilityState === "hidden") return null;
    accountUsageCheckInFlight = true;
    try {
      let result = await withTimeout(
        callBridge(accountUsagePath, {}, { timeoutMs: accountUsageTimeoutMs }),
        accountUsageTimeoutMs,
        "读取官方账号额度超时",
      );
      if (result?.status === "error" || result?.stale) {
        try {
          const fallback = await withTimeout(
            readAccountUsageFromAppServer(result),
            accountUsageTimeoutMs,
            "读取 Codex 官方额度超时",
          );
          if (fallback?.status === "ok") result = fallback;
        } catch {
          // Preserve the original backend error. It is normally more actionable
          // when the current Codex asset does not expose AppServerManager yet.
        }
      }
      renderAccountUsage(result);
      return result;
    } catch (error) {
      renderAccountUsage({
        status: "error",
        message: typeof error?.message === "string" && error.message
          ? error.message
          : String(error),
      });
      return null;
    } finally {
      accountUsageCheckInFlight = false;
      if (accountUsagePollingEnabled) scheduleAccountUsageCheck();
    }
  };

  const syncAccountUsageMount = () => {
    if (accountUsageLastResult?.status === "ok") {
      renderAccountUsage(accountUsageLastResult);
    }
  };

  const openSettings = async () => {
    if (settingsOpenPending) return;
    if (runtimeHealthState === "unavailable") {
      // 红色状态可能来自页面卡顿的误判，或桥接已恢复而下一轮检查未到；
      // 当场复查一次，仍连不上才提示。
      settingsOpenPending = true;
      let health;
      try {
        health = await checkRuntimeHealth();
      } finally {
        settingsOpenPending = false;
      }
      if (health.state === "healthy") {
        openSettingsOverlay();
        return;
      }
      window.alert(
        "Codey 与 Codex 的连接已中断，当前配置面板无法连接。"
        + "Codey 会继续尝试自动恢复；若长时间仍未恢复，请退出 Codex 后重新启动 Codey。",
      );
      return;
    }
    openSettingsOverlay();
  };

  // 配置面板按需加载；悬停停留或按下、聚焦时提前加载，点击时直接打开。
  // 掠过按钮不加载，失败也不提示，错误与重试留给真正的点击。
  const settingsPreloadDelayMs = 120;
  let settingsPreloadTimer = 0;
  const preloadSettingsOverlay = () => {
    window.clearTimeout(settingsPreloadTimer);
    settingsPreloadTimer = 0;
    const overlay = window.__codeySettingsOverlay;
    if (runtimeHealthState === "unavailable"
      || !overlay?.__codeyLazyLoader
      || typeof overlay.load !== "function") return;
    void Promise.resolve().then(() => overlay.load()).catch(() => {});
  };
  const scheduleSettingsPreload = () => {
    window.clearTimeout(settingsPreloadTimer);
    settingsPreloadTimer = window.setTimeout(preloadSettingsOverlay, settingsPreloadDelayMs);
  };
  const cancelSettingsPreload = () => {
    window.clearTimeout(settingsPreloadTimer);
    settingsPreloadTimer = 0;
  };

  const openSettingsOverlay = () => {
    if (window.__codeySettingsOverlay?.toggle) {
      window.__codeySettingsOverlay.toggle();
      return;
    }
    const detail = String(window.__codeyOverlayError || "").split("\n")[0];
    window.alert(detail
      ? `Codey 内嵌配置面板加载失败：${detail}`
      : "Codey 内嵌配置面板尚未加载，请退出 Codex 后重新启动 Codey");
  };

  const mountableRect = (element) => {
    if (!(element instanceof HTMLElement)) return null;
    const style = window.getComputedStyle(element);
    const rect = element.getBoundingClientRect();
    return style.display !== "none"
      && style.visibility !== "hidden"
      && rect.width > 0
      && rect.height > 0
      ? rect
      : null;
  };

  // Codex 打开模态对话框时只给图标栏等背景内容补 aria-hidden，布局不变；
  // 把它当成隐藏会让对话框弹出期间的扫描把入口当成失效挂载卸载。
  const railMountRect = (element) =>
    element instanceof HTMLElement && element.closest("[hidden]")
      ? null
      : mountableRect(element);

  const isDecorativeRailDivider = (element) =>
    element.getAttribute?.("aria-hidden") === "true"
    && (element.children?.length ?? 0) === 0
    && element.tagName !== "BUTTON";

  const isScrollableNavigationContainer = (element) => {
    if (!(element instanceof HTMLElement)) return false;
    if (
      element.classList?.contains?.("overflow-y-auto")
      || element.classList?.contains?.("overflow-y-scroll")
      || element.classList?.contains?.("vertical-scroll-fade-mask")
    ) {
      return true;
    }
    const style = window.getComputedStyle?.(element);
    if (style?.overflowY === "auto" || style?.overflowY === "scroll") {
      return true;
    }
    return Boolean(element.querySelector?.("[data-sidebar-destination]"));
  };

  const elementClassText = (element) => {
    if (!element) return "";
    if (typeof element.className === "string" && element.className) {
      return element.className;
    }
    return typeof element.getAttribute === "function"
      ? String(element.getAttribute("class") || "")
      : "";
  };

  const elementHasClass = (element, token) => {
    if (!element) return false;
    if (typeof element.classList?.contains === "function") {
      return element.classList.contains(token);
    }
    const raw = elementClassText(element);
    if (!raw || !raw.includes(token)) return false;
    return raw.trim().split(/\s+/).includes(token);
  };

  const isConnectedToDocument = (element) => {
    if (!element || element.isConnected === false) return false;
    let cursor = element;
    while (cursor.parentElement) {
      cursor = cursor.parentElement;
      if (cursor === document.documentElement || cursor === document.body) {
        return true;
      }
      if (cursor.isConnected === false) return false;
    }
    return cursor === document.documentElement || cursor === document.body;
  };

  const hasAncestorClass = (element, token, stopAt = null) => {
    let cursor = element?.parentElement || null;
    while (cursor instanceof HTMLElement) {
      if (elementHasClass(cursor, token)) return true;
      if (cursor === stopAt) break;
      cursor = cursor.parentElement;
    }
    return false;
  };

  const findLowestCommonAncestor = (first, second, stopAt = null) => {
    const ancestors = new Set();
    let cursor = first;
    while (cursor instanceof HTMLElement) {
      ancestors.add(cursor);
      if (cursor === stopAt) break;
      cursor = cursor.parentElement;
    }
    cursor = second;
    while (cursor instanceof HTMLElement) {
      if (ancestors.has(cursor)) return cursor;
      if (cursor === stopAt) break;
      cursor = cursor.parentElement;
    }
    return null;
  };

  const isHorizontalActionGroup = (element) => {
    if (!(element instanceof HTMLElement) || element.tagName !== "DIV" || element.hasAttribute?.("role")) {
      return false;
    }
    if (elementHasClass(element, "flex-col")) return false;
    const style = window.getComputedStyle?.(element);
    if (style?.flexDirection === "column") return false;
    return elementHasClass(element, "flex")
      || elementHasClass(element, "inline-flex")
      || elementHasClass(element, "items-center")
      || elementHasClass(element, "empty:hidden")
      || style?.display === "flex"
      || style?.display === "inline-flex";
  };

  const isRailProfileReactControl = (candidate) =>
    window.__codeySharedRuntime?.reactInternalGraphIncludes?.(
      candidate,
      (value) => typeof value === "string" && railProfileReactIds.has(value),
      { ancestorDepth: 4 },
    ) === true;

  const isSidebarUsageControl = (candidate) => {
    if (
      !(candidate instanceof HTMLElement)
      || candidate.id === buttonId
      || candidate.closest?.(`#${accountUsageId}`)
    ) {
      return false;
    }
    if (
      window.__codeySharedRuntime?.reactInternalGraphIncludes?.(
        candidate,
        (value) => typeof value === "string" && ambientUsageReactIdPattern.test(value),
        { ancestorDepth: 5 },
      ) === true
    ) {
      return true;
    }
    const label = (candidate.getAttribute?.("aria-label") || "").trim();
    if (label && sidebarUsageLabelPattern.test(label)) return true;
    const description = (candidate.getAttribute?.("aria-description") || "").trim();
    if (description && sidebarUsageDescriptionPattern.test(description)) return true;
    if (candidate.querySelector?.("[data-transition-phase], [data-credit-phase]")) {
      return true;
    }
    return Array.from(candidate.querySelectorAll?.("svg") || []).some((svg) => {
      const viewBox = svg.getAttribute?.("viewBox");
      return viewBox === "2.5 2.5 27 27" || viewBox === "0 0 28 28";
    });
  };

  const isSidebarProfileControl = (candidate, footerHost) => {
    if (
      !(candidate instanceof HTMLElement)
      || candidate.id === buttonId
      || candidate.closest?.(`#${accountUsageId}`)
    ) {
      return false;
    }
    if (isRailProfileReactControl(candidate)) return true;
    const label = (candidate.getAttribute?.("aria-label") || "").trim();
    if (label && railProfileLabelPattern.test(label)) return true;
    return hasAncestorClass(candidate, "sidebar-item", footerHost);
  };

  const visibleSidebarFooterHost = (element) => {
    if (
      !(element instanceof HTMLElement)
      || element.id === accountUsageId
      || element.id === buttonId
      || element.closest?.("[hidden]")
    ) {
      return false;
    }
    const style = window.getComputedStyle?.(element);
    if (!style || style.display === "none" || style.visibility === "hidden") return false;
    return (element.getBoundingClientRect?.()?.width || 0) > 0;
  };

  const collectSidebarFooterHosts = () => {
    const hosts = [];
    const seenHosts = new Set();
    const seenNavigations = new Set();
    const addHost = (candidate) => {
      if (
        !(candidate instanceof HTMLElement)
        || seenHosts.has(candidate)
        || !visibleSidebarFooterHost(candidate)
      ) {
        return;
      }
      seenHosts.add(candidate);
      hosts.push(candidate);
    };
    const collectTrailingFromNavigation = (navigation) => {
      if (
        !(navigation instanceof HTMLElement)
        || seenNavigations.has(navigation)
        || navigation.hasAttribute?.("data-app-navigation-rail")
      ) {
        return;
      }
      seenNavigations.add(navigation);
      if (!railMountRect(navigation)) return;
      let sidebarRoot = navigation.parentElement;
      while (
        sidebarRoot instanceof HTMLElement
        && (sidebarRoot.children?.length || 0) <= 1
        && sidebarRoot.parentElement instanceof HTMLElement
        && !sidebarRoot.hasAttribute?.("data-sidebar-navigation-root")
      ) {
        sidebarRoot = sidebarRoot.parentElement;
      }
      if (!(sidebarRoot instanceof HTMLElement)) return;
      const siblings = Array.from(sidebarRoot.children || []);
      const navigationIndex = siblings.findIndex(
        (child) => child === navigation || child.contains?.(navigation),
      );
      if (navigationIndex < 0) return;
      for (const candidate of siblings.slice(navigationIndex + 1)) {
        addHost(candidate);
      }
    };

    for (const anchor of queryWithin(document, sidebarSelector)) {
      const navigation = anchor.matches?.("nav") ? anchor : anchor.closest?.("nav");
      collectTrailingFromNavigation(navigation);
    }
    for (const navRoot of queryWithin(document, sidebarNavigationRootSelector)) {
      if (!(navRoot instanceof HTMLElement) || !railMountRect(navRoot)) continue;
      for (const navigation of Array.from(navRoot.querySelectorAll?.("nav") || [])) {
        collectTrailingFromNavigation(navigation);
      }
    }
    return hosts;
  };

  // 新版单侧边栏把账号与右侧环形额度按钮放到侧边栏底部尾槽：
  // 优先挂在右侧 trailing 动作组内、原生额度图标左侧；额度按钮尚未加载或
  // API-key 线路隐藏额度时仍先占右侧槽，待额度按钮出现后自然位于其左侧。
  const findSidebarFooterButtonMount = () => {
    for (const footerHost of collectSidebarFooterHosts()) {
      const visibleButtons = Array.from(footerHost.querySelectorAll?.("button") || []).filter(
        (candidate) =>
          candidate instanceof HTMLElement
          && candidate.id !== buttonId
          && !candidate.closest?.(`#${accountUsageId}`)
          && Boolean(railMountRect(candidate)),
      );
      if (visibleButtons.length === 0) continue;

      const quotaControl = visibleButtons.find((candidate) => isSidebarUsageControl(candidate)) || null;
      const profileControl = visibleButtons.find(
        (candidate) => candidate !== quotaControl && isSidebarProfileControl(candidate, footerHost),
      ) || null;

      if (quotaControl) {
        if (profileControl) {
          const row = findLowestCommonAncestor(profileControl, quotaControl, footerHost);
          if (row instanceof HTMLElement) {
            const quotaBranch = Array.from(row.children || []).find(
              (child) => child instanceof HTMLElement && child.id !== buttonId && child.contains?.(quotaControl),
            );
            if (quotaBranch instanceof HTMLElement) {
              if (quotaBranch !== quotaControl && isHorizontalActionGroup(quotaBranch)) {
                const before = Array.from(quotaBranch.children || []).find(
                  (child) => child instanceof HTMLElement && child.id !== buttonId && child.contains?.(quotaControl),
                );
                if (before instanceof HTMLElement) {
                  return { target: quotaBranch, before, slot: "sidebar-footer" };
                }
              }
              return { target: row, before: quotaBranch, slot: "sidebar-footer" };
            }
          }
        }
        let slotNode = quotaControl;
        let container = quotaControl.parentElement;
        while (
          container instanceof HTMLElement
          && container !== footerHost
          && !isHorizontalActionGroup(container)
          && container.parentElement instanceof HTMLElement
          && footerHost.contains?.(container.parentElement)
        ) {
          slotNode = container;
          container = container.parentElement;
        }
        if (container instanceof HTMLElement && footerHost.contains?.(container)) {
          return { target: container, before: slotNode, slot: "sidebar-footer" };
        }
      }

      if (profileControl) {
        let cursor = profileControl;
        while (cursor instanceof HTMLElement && cursor !== footerHost) {
          const parent = cursor.parentElement;
          if (!(parent instanceof HTMLElement)) break;
          const siblings = Array.from(parent.children || []);
          const cursorIndex = siblings.indexOf(cursor);
          if (cursorIndex >= 0) {
            const trailingSiblings = siblings
              .slice(cursorIndex + 1)
              .filter(
                (sibling) =>
                  sibling instanceof HTMLElement
                  && sibling.id !== buttonId
                  && sibling.id !== accountUsageId
                  && !isDecorativeRailDivider(sibling),
              );
            const trailingGroup = trailingSiblings.find(
              (sibling) => isHorizontalActionGroup(sibling) && !sibling.contains?.(profileControl),
            );
            if (trailingGroup) {
              const nativeChildren = Array.from(trailingGroup.children || []).filter(
                (child) => child instanceof HTMLElement && child.id !== buttonId,
              );
              const before = nativeChildren.find(
                (child) =>
                  (child.tagName === "BUTTON" && child.hasAttribute?.("data-uniform"))
                  || Boolean(child.querySelector?.("button[data-uniform]")),
              ) || nativeChildren.find((child) => {
                const btn = child.tagName === "BUTTON" ? child : child.querySelector?.("button");
                return Boolean(btn && !elementHasClass(btn, "bg-accent-solid"));
              }) || nativeChildren[0] || null;
              return { target: trailingGroup, before, slot: "sidebar-footer" };
            }
            const rightSlot = trailingSiblings.find(
              (sibling) =>
                (sibling.tagName === "BUTTON" && Boolean(railMountRect(sibling)))
                || Array.from(sibling.querySelectorAll?.("button") || []).some(
                  (candidate) => candidate.id !== buttonId && Boolean(railMountRect(candidate)),
                ),
            );
            if (rightSlot) {
              return { target: parent, before: rightSlot, slot: "sidebar-footer" };
            }
          }
          cursor = parent;
        }
      }
    }
    return null;
  };

  // 图标栏底部的贴底入口：可能是 nav 末尾的 footer 容器（cluster -> stack ->
  // 帮助/个人资料按钮），或在未登录/不支持的认证回退态下直接作为 nav 最后一个
  // 可见子元素的独立设置按钮。滚动导航目的地列表绝不作为底部挂载点。
  const findRailFooterMount = () => {
    const rail = document.querySelector(navigationRailSelector);
    if (!(rail instanceof HTMLElement)) return null;
    if (!railMountRect(rail)) return null;
    const railChildren = [...rail.children].filter(
      (child) =>
        child instanceof HTMLElement
        && child.id !== buttonId
        && !isDecorativeRailDivider(child)
        && railMountRect(child),
    );
    const cluster = railChildren.at(-1);
    if (!(cluster instanceof HTMLElement) || isScrollableNavigationContainer(cluster)) {
      return null;
    }
    if (cluster.tagName === "BUTTON") {
      if (cluster.hasAttribute?.("data-sidebar-destination")) return null;
      return { target: rail, before: cluster, slot: "rail" };
    }
    const stack = cluster.firstElementChild;
    if (!(stack instanceof HTMLElement) || isScrollableNavigationContainer(stack)) {
      return null;
    }
    const controls = [...stack.querySelectorAll("button")]
      .filter((candidate) => candidate.id !== buttonId && railMountRect(candidate));
    if (controls.length === 0) return null;
    const anchor = controls.find((candidate) => railHelpLabelPattern.test(candidate.getAttribute("aria-label") || ""))
      || controls.find((candidate) => isRailProfileReactControl(candidate))
      || [...controls].reverse().find((candidate) => candidate.getAttribute("aria-haspopup") === "menu")
      || controls.find((candidate) => railProfileLabelPattern.test(candidate.getAttribute("aria-label") || ""))
      || (railChildren.length >= 2 && controls.length <= 4 ? controls.at(-1) : null);
    if (!(anchor instanceof HTMLElement)) return null;
    // 菜单按钮外面可能还包着 radix 的触发层，只取 stack 的直接子容器作锚点。
    const before = [...stack.children]
      .find((child) => child instanceof HTMLElement && child.contains(anchor));
    if (!(before instanceof HTMLElement)) return null;
    return { target: stack, before, slot: "rail" };
  };

  const mountedButtonIsUsable = (button) => {
    if (headerMountDirty || !(button instanceof HTMLElement) || !isConnectedToDocument(button)) {
      return false;
    }
    const parent = button.parentElement;
    if (!(parent instanceof HTMLElement)) {
      return false;
    }
    // 模态对话框给背景补的 aria-hidden 不算真实隐藏，与 railMountRect 一致。
    if (button.closest("[hidden]") || button.__codeyRailAnchor?.closest?.("[hidden]")) {
      return false;
    }
    const anchorMatches = parent === button.__codeyRailStack
      && button.nextElementSibling === button.__codeyRailAnchor
      && (button.__codeyRailAnchor !== null || button.previousElementSibling == null);
    if (!anchorMatches) {
      return false;
    }
    if (button.dataset.codeyRailSlot === "true") {
      const rail = button.closest?.(navigationRailSelector);
      return !!rail && isConnectedToDocument(rail);
    }
    if (button.dataset.codeySidebarSlot === "true") {
      return isConnectedToDocument(parent);
    }
    return false;
  };

  const mountButton = () => {
    addStyle();
    const existingButton = document.getElementById(buttonId);
    if (mountedButtonIsUsable(existingButton)) return;
    const mount = findRailFooterMount() || findSidebarFooterButtonMount();
    if (!mount) {
      mountedButtonHost = null;
      existingButton?.remove?.();
      return;
    }
    let button = existingButton;
    if (!button) {
      button = document.createElement("button");
      button.id = buttonId;
      button.type = "button";
      button.setAttribute("aria-label", "打开 Codey 配置");
      button.innerHTML = `${settingsIcon}<span class="codey-runtime-badge" aria-hidden="true">!</span><span class="codey-settings-label">Codey</span>`;
      button.title = "打开 Codey 配置";
      button.addEventListener("click", (event) => {
        event.preventDefault();
        event.stopPropagation();
        void openSettings();
      }, true);
      button.addEventListener("pointerenter", scheduleSettingsPreload, { passive: true });
      button.addEventListener("pointerleave", cancelSettingsPreload, { passive: true });
      button.addEventListener("pointerdown", preloadSettingsOverlay, { passive: true });
      button.addEventListener("focus", preloadSettingsOverlay);
    }
    if (mount.slot === "sidebar-footer") {
      button.dataset.codeySidebarSlot = "true";
      delete button.dataset.codeyRailSlot;
      button.removeAttribute?.("data-codey-rail-slot");
    } else {
      button.dataset.codeyRailSlot = "true";
      delete button.dataset.codeySidebarSlot;
      button.removeAttribute?.("data-codey-sidebar-slot");
    }
    mountedButtonHost = mount.target;
    button.__codeyRailStack = mount.target;
    button.__codeyRailAnchor = mount.before;
    if (button.parentElement !== mount.target || button.nextElementSibling !== mount.before) {
      if (mount.before) {
        mount.target.insertBefore(button, mount.before);
      } else {
        mount.target.appendChild(button);
      }
    }
    applyUpdateBadge(button);
    headerMountDirty = false;
  };

  const finishSessionToolsLoad = () => {
    if (window.__codeySessionToolsInjectLoaded !== true) return false;
    disarmSessionToolsInteraction();
    bootstrapObserver?.disconnect();
    bootstrapObserver = null;
    ensureOpenStateObserver?.();
    return true;
  };

  const loadSessionTools = () => {
    if (finishSessionToolsLoad()) return Promise.resolve(true);
    if (sessionToolsLoadPromise) return sessionToolsLoadPromise;
    sessionToolsLoadPromise = Promise.resolve(callBridge(
      sessionToolsLoadPath,
      {},
      { timeoutMs: updateCheckTimeoutMs },
    ))
      .then((result) => {
        if (!result || result.status !== "ok") {
          throw new Error(result?.message || "会话工具加载请求失败");
        }
        if (window.__codeySessionToolsInjectLoaded !== true) {
          throw new Error(window.__codeySessionToolsError || "会话工具未完成初始化");
        }
        return finishSessionToolsLoad();
      })
      .catch((error) => {
        // Runtime.evaluate can time out while the renderer keeps executing the
        // already-started script. If initialization completed before the bridge
        // rejection reached this page, treat it as success and always release
        // the bootstrap observer/listeners.
        if (finishSessionToolsLoad()) return true;
        sessionToolsLoadPromise = null;
        console.warn("[Codey] session tools lazy load failed", error);
        return false;
      });
    return sessionToolsLoadPromise;
  };

  const loadSessionToolsFromInteraction = (event) => {
    const target = event?.target instanceof Element
      ? event.target
      : event?.target?.parentElement;
    if (!target?.closest?.(sidebarSelector)) return;
    void loadSessionTools();
  };

  const armSessionToolsInteraction = () => {
    if (
      typeof document.addEventListener !== "function"
      || sessionToolsInteractionArmed
      || sessionToolsLoadPromise
      || window.__codeySessionToolsInjectLoaded === true
    ) return;
    sessionToolsInteractionArmed = true;
    document.addEventListener("pointerover", loadSessionToolsFromInteraction, {
      capture: true,
      passive: true,
    });
    document.addEventListener("pointerdown", loadSessionToolsFromInteraction, {
      capture: true,
      passive: true,
    });
    document.addEventListener("focusin", loadSessionToolsFromInteraction, true);
  };

  const disarmSessionToolsInteraction = () => {
    if (!sessionToolsInteractionArmed) return;
    sessionToolsInteractionArmed = false;
    document.removeEventListener("pointerover", loadSessionToolsFromInteraction, true);
    document.removeEventListener("pointerdown", loadSessionToolsFromInteraction, true);
    document.removeEventListener("focusin", loadSessionToolsFromInteraction, true);
  };

  const scheduleSessionToolsIdleLoad = () => {
    if (
      sessionToolsIdleLoadScheduled
      || sessionToolsLoadPromise
      || window.__codeySessionToolsInjectLoaded === true
    ) return;
    sessionToolsIdleLoadScheduled = true;
    const run = () => {
      sessionToolsIdleLoadScheduled = false;
      void loadSessionTools();
    };
    if (typeof window.requestIdleCallback === "function") {
      window.requestIdleCallback(run, { timeout: sessionToolsIdleLoadTimeoutMs });
      return;
    }
    window.setTimeout(run, 1_000);
  };

  const scan = (root = document) => {
    mountButton();
    syncAccountUsageMount();
  };

  const scheduleScan = (root = document) => {
    window.clearTimeout(scanTimer);
    scanTimer = window.setTimeout(() => {
      scanTimer = 0;
      scan(root);
    }, 60);
  };

  const invalidateHeaderMount = (root = document) => {
    headerMountDirty = true;
    scheduleScan(root || document);
  };

  const appServerRequestClient = () => (
    window.__codeySharedRuntime?.appServerRequestClient?.() ?? null
  );
  const bootstrapReloadMcpServers = async () => {
    const client = appServerRequestClient();
    if (client) {
      await client.sendRequest("config/mcpServer/reload", {});
      return { ok: true };
    }
    const loaded = await loadSessionTools();
    if (
      loaded
      && typeof window.__codeyReloadMcpServers === "function"
      && window.__codeyReloadMcpServers !== bootstrapReloadMcpServers
    ) {
      return window.__codeyReloadMcpServers();
    }
    const error = new Error("当前 Codex 暂不支持MCP 配置刷新，请稍后重试");
    error.code = "codey_capability_unavailable";
    throw error;
  };
  if (typeof window.__codeyReloadMcpServers !== "function") {
    window.__codeyReloadMcpServers = bootstrapReloadMcpServers;
  }

  if (rendererCoreAlreadyLoaded) return;
  window.addEventListener?.(updateAvailableEvent, (event) => {
    const result = "detail" in event
      ? event.detail
      : window.__codeyUpdateAvailability;
    setUpdateAvailability(result, { dispatch: false });
    if (!hasDetectedUpdate()) scheduleUpdateCheck();
  });
  window.addEventListener?.(configChangedEvent, (event) => {
    const policy = event.detail?.config?.codeyUpdatePolicy;
    if (["off", "stable", "experimental"].includes(policy) && codeyUpdatePolicy !== policy) {
      setAutomaticUpdateChecks(policy);
      if (policy !== "off") scheduleUpdateCheck(0);
    }
    accountUsageLastResult = null;
    accountUsagePollingEnabled = true;
    scheduleAccountUsageCheck(0);
  });
  // Arm before React mounts the sidebar. The handler itself filters to sidebar
  // targets, so this closes the observer/debounce race without moving the heavy
  // session-tools evaluation into startup.
  armSessionToolsInteraction();
  scheduleSessionToolsIdleLoad();
  scan();
  void hydrateUpdateAvailability();
  void checkRuntimeHealth();
  scheduleAccountUsageCheck(250);

  const headerNodesChanged = (nodes) => {
    for (const node of nodes || []) {
      if (
        node instanceof HTMLElement
        && node.id !== buttonId
        && node.id !== accountUsageId
      ) {
        return true;
      }
    }
    return false;
  };

  const isSidebarFooterMutationTarget = (target) => {
    if (!(target instanceof HTMLElement)) return false;
    if (mountedButtonHost && (target === mountedButtonHost || mountedButtonHost.contains?.(target))) {
      return true;
    }
    if (
      target.getAttribute?.("data-codey-usage-host") === "true"
      || target.closest?.("[data-codey-usage-host]")
    ) {
      return true;
    }
    return Boolean(target.closest?.(sidebarNavigationRootSelector)) && !target.closest?.("nav");
  };

  const codeyTimed = (name, count, run) => (
    typeof window.__codeySharedRuntime?.codeyTimed === "function"
      ? window.__codeySharedRuntime.codeyTimed(name, count, run)
      : run()
  );
  const tokenMatchesOpenWithinDirectClass = (token) =>
    Boolean(
      token && (
        openWithinDynamicDirectClasses.has(token)
        || openWithinHashedCardClassPattern.test(token)
      ),
    );
  const elementHasOpenWithinDirectClass = (element) => {
    const raw = elementClassText(element);
    if (!raw) return false;
    for (const token of openWithinDynamicDirectClasses) {
      if (raw.includes(token) && elementHasClass(element, token)) return true;
    }
    if (!raw.includes("card-")) return false;
    return raw.trim().split(/\s+/).some((token) => {
      if (!tokenMatchesOpenWithinDirectClass(token)) return false;
      openWithinDynamicDirectClasses.add(token);
      openWithinDynamicAncestorClasses.add(token);
      return true;
    });
  };
  const tokenMatchesOpenWithinAncestor = (token, isButton) => {
    if (!token) return false;
    if (
      token === "group"
      || token.startsWith("group/")
      || openWithinDynamicAncestorClasses.has(token)
      || openWithinHashedCardClassPattern.test(token)
    ) {
      openWithinDynamicAncestorClasses.add(token);
      return true;
    }
    if (token.includes("button[data-state=open]")) {
      openWithinDynamicButtonAncestorClasses.add(token);
      return Boolean(isButton);
    }
    if (
      token.includes("[data-state=open]")
      || token.includes("data-[state=open]")
    ) {
      openWithinDynamicAncestorClasses.add(token);
      return true;
    }
    return Boolean(isButton && openWithinDynamicButtonAncestorClasses.has(token));
  };
  const elementMatchesOpenWithinAncestor = (element, isButton) => {
    const raw = elementClassText(element);
    if (!raw) return false;
    for (const token of openWithinDynamicAncestorClasses) {
      if (raw.includes(token) && elementHasClass(element, token)) return true;
    }
    if (isButton) {
      for (const token of openWithinDynamicButtonAncestorClasses) {
        if (raw.includes(token) && elementHasClass(element, token)) return true;
      }
    }
    if (
      !raw.includes("group/")
      && !raw.includes("data-state=open")
      && !raw.includes("state=open")
      && !raw.includes("card-")
    ) {
      return false;
    }
    return raw
      .trim()
      .split(/\s+/)
      .some((token) => tokenMatchesOpenWithinAncestor(token, isButton));
  };
  const isElementConnected = (element) => {
    if (!element || element.isConnected === false) return false;
    let cursor = element.parentElement;
    while (cursor) {
      if (cursor.isConnected === false) return false;
      cursor = cursor.parentElement;
    }
    return true;
  };
  const syncOpenWithinContainers = () => {
    const nextContainers = new Set();
    for (const element of [...openStateElements]) {
      if (
        !isElementConnected(element)
        || element.getAttribute?.("data-state") !== "open"
      ) {
        openStateElements.delete(element);
        continue;
      }
      const parent = element.parentElement;
      if (
        parent
        && (
          elementHasOpenWithinDirectClass(parent)
          || elementHasOpenWithinDirectClass(parent.parentElement)
        )
      ) {
        nextContainers.add(parent);
      }
      const isButton = String(element.tagName || "").toUpperCase() === "BUTTON";
      let cursor = parent;
      while (cursor) {
        if (elementMatchesOpenWithinAncestor(cursor, isButton)) {
          nextContainers.add(cursor);
        }
        cursor = cursor.parentElement;
      }
    }
    for (const container of [...syncedOpenContainers]) {
      if (!nextContainers.has(container)) {
        container.removeAttribute?.(openWithinAttribute);
        syncedOpenContainers.delete(container);
      }
    }
    for (const container of nextContainers) {
      if (!syncedOpenContainers.has(container)) {
        container.setAttribute?.(openWithinAttribute, "");
        syncedOpenContainers.add(container);
      }
    }
  };
  const collectOpenStateElements = (root = document) => {
    let dirty = false;
    for (const element of queryWithin(root, '[data-state="open"]')) {
      if (!openStateElements.has(element)) {
        openStateElements.add(element);
        dirty = true;
      }
    }
    for (const element of [...openStateElements]) {
      if (
        !isElementConnected(element)
        || element.getAttribute?.("data-state") !== "open"
      ) {
        openStateElements.delete(element);
        dirty = true;
      }
    }
    if (dirty || syncedOpenContainers.size > 0) {
      syncOpenWithinContainers();
    }
  };
  const collectAddedOpenStateElements = (nodes) => {
    let dirty = false;
    for (const node of nodes || []) {
      const element = node instanceof HTMLElement ? node : null;
      if (!element) continue;
      if (element.tagName === "LINK") {
        bindStylesheetPatchOnLink(element);
      }
      if (
        element.getAttribute?.("data-state") === "open"
        && !openStateElements.has(element)
      ) {
        openStateElements.add(element);
        dirty = true;
      }
      if (typeof element.querySelectorAll === "function") {
        for (const descendant of element.querySelectorAll('[data-state="open"]')) {
          if (!openStateElements.has(descendant)) {
            openStateElements.add(descendant);
            dirty = true;
          }
        }
      }
    }
    if (dirty) {
      syncOpenWithinContainers();
    }
  };
  const unescapeCssClassToken = (rawToken) =>
    String(rawToken || "")
      .replace(/\\([0-9a-fA-F]{1,6})\s?/g, (_, hex) => {
        const codePoint = Number.parseInt(hex, 16);
        return Number.isFinite(codePoint) ? String.fromCodePoint(codePoint) : "";
      })
      .replace(/\\(.)/g, "$1");
  const openWithinDirectSelectorClassPattern =
    /\.((?:\\[0-9a-fA-F]{1,6}\s?|\\.|[A-Za-z0-9_-])+)\s*>\s*\*\s*\)/g;
  const openWithinAncestorSelectorClassPattern =
    /\.((?:\\[0-9a-fA-F]{1,6}\s?|\\.|[A-Za-z0-9_-])+)(?:\)|\s)*?(?=:is\([^)]*\[data-codey-open-within\]|\[data-codey-open-within\])/g;
  const harvestOpenWithinClassesFromText = (text) => {
    if (typeof text !== "string" || !text.includes(openWithinAttribute)) {
      return false;
    }
    let added = false;
    for (const match of text.matchAll(openWithinDirectSelectorClassPattern)) {
      const token = unescapeCssClassToken(match[1]);
      if (!token) continue;
      if (!openWithinDynamicDirectClasses.has(token)) {
        openWithinDynamicDirectClasses.add(token);
        added = true;
      }
      if (!openWithinDynamicAncestorClasses.has(token)) {
        openWithinDynamicAncestorClasses.add(token);
        added = true;
      }
    }
    for (const match of text.matchAll(openWithinAncestorSelectorClassPattern)) {
      const token = unescapeCssClassToken(match[1]);
      if (!token) continue;
      const targetSet = token.includes("button[data-state=open]")
        ? openWithinDynamicButtonAncestorClasses
        : openWithinDynamicAncestorClasses;
      if (!targetSet.has(token)) {
        targetSet.add(token);
        added = true;
      }
    }
    return added;
  };
  const harvestOpenWithinClassesFromRuleList = (rules) => {
    if (!rules) return false;
    let added = false;
    for (let index = 0; index < rules.length; index += 1) {
      const rule = rules[index];
      if (!rule) continue;
      if (harvestOpenWithinClassesFromText(rule.selectorText || rule.cssText)) {
        added = true;
      }
      if (rule.cssRules && harvestOpenWithinClassesFromRuleList(rule.cssRules)) {
        added = true;
      }
    }
    return added;
  };
  const rewriteOpenStateCssText = (cssText) => {
    if (typeof cssText !== "string" || !cssText.includes("data-state")) {
      return cssText;
    }
    const rewritten = cssText.replace(
      openStateCssDataStateHasPattern,
      `[${openWithinAttribute}]`,
    );
    harvestOpenWithinClassesFromText(rewritten);
    return rewritten;
  };
  const selectorHasOpenStateHas = (selectorText) =>
    typeof selectorText === "string"
    && selectorText.includes(":has(")
    && selectorText.includes("data-state");
  const ruleListHasOpenStateHasSelector = (rules) => {
    if (!rules) return false;
    for (let index = 0; index < rules.length; index += 1) {
      const rule = rules[index];
      if (!rule) continue;
      if (selectorHasOpenStateHas(rule.selectorText)) return true;
      if (rule.cssRules && ruleListHasOpenStateHasSelector(rule.cssRules)) {
        return true;
      }
    }
    return false;
  };
  const harvestOpenWithinClassesFromMeta = (ruleText) => {
    const match = openWithinClassesMetaPattern.exec(ruleText);
    if (!match) return { found: false, added: false };
    try {
      const parsed = JSON.parse(decodeURIComponent(match[1]));
      if (!parsed || typeof parsed !== "object") return { found: false, added: false };
      let added = false;
      for (const token of Array.isArray(parsed.d) ? parsed.d : []) {
        if (typeof token !== "string" || !token) continue;
        if (!openWithinDynamicDirectClasses.has(token)) {
          openWithinDynamicDirectClasses.add(token);
          added = true;
        }
        if (!openWithinDynamicAncestorClasses.has(token)) {
          openWithinDynamicAncestorClasses.add(token);
          added = true;
        }
      }
      for (const token of Array.isArray(parsed.a) ? parsed.a : []) {
        if (typeof token !== "string" || !token) continue;
        if (!openWithinDynamicAncestorClasses.has(token)) {
          openWithinDynamicAncestorClasses.add(token);
          added = true;
        }
      }
      for (const token of Array.isArray(parsed.b) ? parsed.b : []) {
        if (typeof token !== "string" || !token) continue;
        if (!openWithinDynamicButtonAncestorClasses.has(token)) {
          openWithinDynamicButtonAncestorClasses.add(token);
          added = true;
        }
      }
      return { found: true, added };
    } catch {
      return { found: false, added: false };
    }
  };
  const patchLoadedOpenStateStylesheets = () => {
    const sheets = document.styleSheets;
    if (!sheets || typeof sheets.length !== "number") return 0;
    let patchedCount = 0;
    let harvestedNewClasses = false;
    for (let index = 0; index < sheets.length; index += 1) {
      const sheet = sheets[index];
      const ownerNode = sheet?.ownerNode;
      if (
        !ownerNode
        || ownerNode.id === styleId
        || ownerNode.getAttribute?.(openStateCssPatchedDatasetKey) === "true"
      ) {
        continue;
      }
      let rules;
      try {
        rules = sheet.cssRules;
      } catch {
        continue;
      }
      if (!rules || typeof rules.length !== "number" || rules.length === 0) {
        continue;
      }
      const lastRuleText = String(rules[rules.length - 1]?.cssText || "");
      if (lastRuleText.includes(openStateCssPatchedMarker)) {
        const metaResult = harvestOpenWithinClassesFromMeta(lastRuleText);
        if (metaResult.found) {
          if (metaResult.added) harvestedNewClasses = true;
        } else if (harvestOpenWithinClassesFromRuleList(rules)) {
          harvestedNewClasses = true;
        }
        ownerNode.setAttribute?.(openStateCssPatchedDatasetKey, "true");
        continue;
      }
      if (!ruleListHasOpenStateHasSelector(rules)) {
        ownerNode.setAttribute?.(openStateCssPatchedDatasetKey, "true");
        continue;
      }
      const chunks = new Array(rules.length + 1);
      for (let ruleIndex = 0; ruleIndex < rules.length; ruleIndex += 1) {
        chunks[ruleIndex] = rewriteOpenStateCssText(
          String(rules[ruleIndex]?.cssText || ""),
        );
      }
      chunks[rules.length] = `:root{${openStateCssPatchedMarker}:1}`;
      const nextCssText = chunks.join("\n");
      const tagName = String(ownerNode.tagName || "").toUpperCase();
      if (tagName === "STYLE") {
        ownerNode.textContent = nextCssText;
        ownerNode.setAttribute?.(openStateCssPatchedDatasetKey, "true");
        patchedCount += 1;
        harvestedNewClasses = true;
        continue;
      }
      if (tagName === "LINK" && ownerNode.parentElement) {
        const replacement = document.createElement("style");
        replacement.setAttribute?.(openStateCssPatchedDatasetKey, "true");
        const href =
          ownerNode.getAttribute?.("data-href")
          || ownerNode.getAttribute?.("href");
        if (href) replacement.setAttribute?.("data-href", href);
        const media = ownerNode.getAttribute?.("media");
        if (media) replacement.setAttribute?.("media", media);
        const nonce = ownerNode.nonce || ownerNode.getAttribute?.("nonce");
        if (nonce) replacement.setAttribute?.("nonce", nonce);
        replacement.textContent = nextCssText;
        if (typeof ownerNode.parentElement.insertBefore === "function") {
          ownerNode.parentElement.insertBefore(replacement, ownerNode);
        } else {
          ownerNode.parentElement.appendChild?.(replacement);
        }
        try {
          sheet.disabled = true;
        } catch {}
        ownerNode.remove?.();
        patchedCount += 1;
        harvestedNewClasses = true;
      }
    }
    if (harvestedNewClasses && openStateElements.size > 0) {
      syncOpenWithinContainers();
    }
    return patchedCount;
  };
  const bindStylesheetPatchOnLink = (element) => {
    if (
      !element
      || String(element.tagName || "").toUpperCase() !== "LINK"
      || element.getAttribute?.(openStateCssPatchedDatasetKey) === "true"
    ) {
      return;
    }
    const rel = String(element.getAttribute?.("rel") || "").toLowerCase();
    if (rel && !rel.split(/\s+/).includes("stylesheet")) return;
    if (element.sheet) {
      patchLoadedOpenStateStylesheets();
      if (element.getAttribute?.(openStateCssPatchedDatasetKey) === "true") {
        return;
      }
    }
    if (boundStylesheetLinks.has(element)) return;
    boundStylesheetLinks.add(element);
    element.addEventListener?.(
      "load",
      () => {
        patchLoadedOpenStateStylesheets();
      },
      { once: true },
    );
  };
  patchLoadedOpenStateStylesheets();
  for (const link of queryWithin(document.documentElement, "link")) {
    bindStylesheetPatchOnLink(link);
  }
  collectOpenStateElements(document);
  const handleOpenStateMutationsImpl = (mutations) => {
    let needsSync = false;
    for (const mutation of mutations) {
      const target = mutation.target instanceof HTMLElement
        ? mutation.target
        : mutation.target?.parentElement;
      if (mutation.type === "attributes") {
        if (
          mutation.attributeName === "data-state"
          || (
            mutation.attributeName == null
            && target
            && (openStateElements.has(target) || target.hasAttribute?.("data-state"))
          )
        ) {
          if (target?.getAttribute?.("data-state") === "open") {
            if (!openStateElements.has(target)) {
              openStateElements.add(target);
              needsSync = true;
            }
          } else if (target && openStateElements.delete(target)) {
            needsSync = true;
          }
        }
        continue;
      }
      if (mutation.type !== "childList") continue;
      const conversationTurn = target?.closest?.("[data-turn-key]");
      if (conversationTurn && conversationTurn.isConnected !== false) {
        continue;
      }
      if (
        openStateElements.size > 0
        && (mutation.removedNodes?.length ?? 0) > 0
      ) {
        needsSync = true;
      }
      if (
        target?.id === accountUsageId
        || target?.closest?.(`#${accountUsageId}`)
        || target?.id === buttonId
        || target?.closest?.(`#${buttonId}`)
      ) {
        continue;
      }
      if (
        !bootstrapObserver
        && (
          ((mutation.removedNodes?.length ?? 0) > 0
            && mountedButtonHost
            && !isConnectedToDocument(mountedButtonHost))
          || (
            isSidebarFooterMutationTarget(target)
            && (headerNodesChanged(mutation.addedNodes) || headerNodesChanged(mutation.removedNodes))
          )
        )
      ) {
        invalidateHeaderMount(target || document);
      }
      if ((mutation.addedNodes?.length ?? 0) > 0) {
        collectAddedOpenStateElements(mutation.addedNodes);
      }
    }
    if (needsSync) syncOpenWithinContainers();
  };
  const handleOpenStateMutations = (mutations) =>
    codeyTimed(
      "renderer-inject.openStateMutations",
      mutations?.length ?? 0,
      () => handleOpenStateMutationsImpl(mutations),
    );
  const openStateMutationOptions = {
    attributes: true,
    attributeFilter: ["data-state"],
    childList: true,
    subtree: true,
  };
  ensureOpenStateObserver = () => {
    if (openStateObserver || bootstrapObserver) return;
    const dispatcher = window.__codeyMutationDispatcher;
    if (typeof dispatcher?.subscribe === "function") {
      const unsubscribe = dispatcher.subscribe(
        handleOpenStateMutations,
        openStateMutationOptions,
      );
      if (dispatcher.snapshot?.().observerInstalled) {
        openStateObserver = { disconnect: unsubscribe };
        return;
      }
      unsubscribe?.();
    }
    if (typeof MutationObserver === "function" && document.documentElement) {
      const observer = new MutationObserver(handleOpenStateMutations);
      observer.observe(document.documentElement, openStateMutationOptions);
      openStateObserver = observer;
    }
  };
  const handleBootstrapMutations = (mutations) =>
    codeyTimed("renderer-inject.bootstrapMutations", mutations?.length ?? 0, () => handleBootstrapMutationsImpl(mutations));
  const handleBootstrapMutationsImpl = (mutations) => {
    handleOpenStateMutationsImpl(mutations);
    for (const mutation of mutations) {
      const target = mutation.target instanceof HTMLElement
        ? mutation.target
        : mutation.target?.parentElement;
      if (mutation.type === "attributes") {
        if (
          mutation.attributeName === "data-state"
          || (
            mutation.attributeName == null
            && target
            && (openStateElements.has(target) || target.hasAttribute?.("data-state"))
          )
          && !target?.matches?.(navigationRailSelector)
          && !target?.matches?.(sidebarSelector)
        ) {
          continue;
        }
      }
      const conversationTurn = target?.closest?.("[data-turn-key]");
      if (
        mutation.type === "childList"
        && conversationTurn
        && conversationTurn.isConnected !== false
      ) {
        continue;
      }
      if (
        target?.id === accountUsageId
        || target?.closest?.(`#${accountUsageId}`)
        || target?.id === buttonId
        || target?.closest?.(`#${buttonId}`)
      ) {
        continue;
      }
      const nativeChildrenChanged = mutation.type === "childList" && (
        headerNodesChanged(mutation.addedNodes)
        || headerNodesChanged(mutation.removedNodes)
      );
      const usageTreeChanged = accountUsageLastResult?.status === "ok"
        && [...(mutation.addedNodes || []), ...(mutation.removedNodes || [])].some((node) => {
          const element = node instanceof HTMLElement ? node : null;
          return element?.id === accountUsageId
            || !!element?.querySelector?.(`#${accountUsageId}`);
        });
      if (
        accountUsageLastResult?.status === "ok"
        && (
          usageTreeChanged
          || (
            nativeChildrenChanged
            && (
              target?.getAttribute?.("data-codey-usage-host") === "true"
              || target?.closest?.("[data-codey-usage-host]")
            )
          )
        )
      ) {
        if (nativeChildrenChanged) headerMountDirty = true;
        scheduleScan(target || document);
        return;
      }
      if (mutation.type === "attributes") {
        if (
          target?.matches?.(navigationRailSelector)
          || target?.matches?.(sidebarNavigationRootSelector)
          || target?.matches?.(sidebarSelector)
          || (mutation.attributeName === "hidden" && isSidebarFooterMutationTarget(target))
        ) {
          if (
            target.matches?.(navigationRailSelector)
            || target.matches?.(sidebarNavigationRootSelector)
            || mutation.attributeName === "hidden"
          ) {
            headerMountDirty = true;
          }
          scheduleScan(target);
          return;
        }
        continue;
      }
      const targetRail = target?.matches?.(navigationRailSelector)
        ? target
        : target?.closest?.(navigationRailSelector);
      const railChildrenChanged = targetRail && nativeChildrenChanged;
      if (railChildrenChanged) {
        headerMountDirty = true;
        scheduleScan(targetRail);
        return;
      }
      if (
        ((mutation.removedNodes?.length ?? 0) > 0
          && mountedButtonHost
          && !isConnectedToDocument(mountedButtonHost))
        || (isSidebarFooterMutationTarget(target) && nativeChildrenChanged)
      ) {
        headerMountDirty = true;
        scheduleScan(target || document);
        return;
      }
      for (const node of mutation.addedNodes || []) {
        const element = node instanceof HTMLElement ? node : null;
        if (!element) continue;
        // One combined probe rejects the overwhelmingly common streaming case
        // in two subtree walks instead of four.
        const matched = element.matches?.(bootstrapProbeSelector)
          ? element
          : element.querySelector?.(bootstrapProbeSelector);
        if (!matched) continue;
        if (
          element.matches?.(navigationRailSelector)
          || element.querySelector?.(navigationRailSelector)
          || element.matches?.(sidebarNavigationRootSelector)
          || element.querySelector?.(sidebarNavigationRootSelector)
          || !mountedButtonHost
          || !isConnectedToDocument(mountedButtonHost)
        ) {
          headerMountDirty = true;
        }
        scheduleScan(element);
        return;
      }
    }
  };
  const bootstrapMutationOptions = {
    attributes: true,
    attributeFilter: [
      "data-app-navigation-rail",
      "data-sidebar-navigation-root",
      "data-app-action-sidebar-scroll",
      "data-app-action-sidebar-section",
      "data-app-action-sidebar-thread-id",
      "data-app-action-sidebar-thread-title",
      "data-app-action-sidebar-project-id",
      "data-app-action-sidebar-project-row",
      "data-state",
      "hidden",
      "aria-hidden",
    ],
    childList: true,
    subtree: true,
  };
  const mutationDispatcher = window.__codeyMutationDispatcher;
  if (typeof mutationDispatcher?.subscribe === "function") {
    const unsubscribe = mutationDispatcher.subscribe(
      handleBootstrapMutations,
      bootstrapMutationOptions,
    );
    if (mutationDispatcher.snapshot?.().observerInstalled) {
      bootstrapObserver = { disconnect: unsubscribe };
    } else {
      unsubscribe?.();
    }
  }
  if (!bootstrapObserver) {
    bootstrapObserver = new MutationObserver(handleBootstrapMutations);
    bootstrapObserver.observe(document.documentElement, bootstrapMutationOptions);
  }

  window.__codeyLoadSessionTools = loadSessionTools;
  window.__codeyRendererScan = scan;
  window.__codeyRendererInvalidateHeaderMount = invalidateHeaderMount;
  window.__codeyRefreshAccountUsage = checkAccountUsage;
  window.__codeyRefreshRuntimeHealth = checkRuntimeHealth;
  window.__codeyPatchOpenStateStylesheets = patchLoadedOpenStateStylesheets;
  window.__codeySyncOpenWithinContainers = syncOpenWithinContainers;

  window.addEventListener?.("focus", () => {
    void loadSessionTools();
    scan();
    scheduleRuntimeHealthCheck(0);
    scheduleAccountUsageCheck(0);
  });
  document.addEventListener?.("visibilitychange", () => {
    if (document.visibilityState !== "hidden") void loadSessionTools();
    scheduleRuntimeHealthCheck(0);
    scheduleAccountUsageCheck(0);
  });
  window.addEventListener?.("pageshow", () => {
    void loadSessionTools();
    scan();
    scheduleRuntimeHealthCheck(0);
  });
  // Commit the idempotency marker only after every synchronous bootstrap step
  // succeeded. If an earlier step throws, CDP can inject this module again.
  window.__codeyRendererCoreLoaded = true;
})();
