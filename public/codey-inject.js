// Sidebar/session tools loaded by renderer-inject.js after Codex's sidebar is
// present. This file also remains useful as a backwards-compatible manual CDP
// testing entry point.
(() => {
  if (window.__codeySessionToolsInjectLoaded) return;
  if (window.__codeySessionToolsInjectLoading) return;
  window.__codeySessionToolsInjectLoading = true;
  let disposeInstall;
  try {
  // Release a failed installation before publishing any replacement callbacks.
  window.__codeySessionToolsInstall?.dispose?.();
  // 旧安装已销毁，先摘除引用：中途抛错时全局不会留下一个已销毁的安装对象，
  // 下一轮加载也不会对着它重复销毁。
  delete window.__codeySessionToolsInstall;
  let disposed = false;
  const rendererSettingsButtonSelector = "#codey-settings-button";
  const toolbarId = "codey-message-toolbar";
  const toastId = "codey-runtime-toast";
  const styleId = "codey-injected-style";
  const selectedClass = "codey-message-selected";
  const sessionExportAttribute = "data-codey-session-export";
  const tasksImportAttribute = "data-codey-tasks-import";
  const batchExportAttribute = "data-codey-batch-export";
  const projectImportAttribute = "data-codey-project-import";
  const sessionDeleteAttribute = "data-codey-session-delete";
  const sidebarActionTooltipId = "codey-sidebar-action-tooltip";
  const threadUpdatedAtAttribute = "data-codey-thread-updated-at";
  const threadUpdatedAtMsAttribute = "data-codey-thread-updated-at-ms";
  const threadRunningAttribute = "data-codey-thread-running";
  const sessionExportIcon = `
    <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">
      <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"></path>
      <polyline points="17 8 12 3 7 8"></polyline>
      <line x1="12" x2="12" y1="3" y2="15"></line>
    </svg>
  `;
  const projectImportIcon = `
    <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">
      <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"></path>
      <polyline points="7 10 12 15 17 10"></polyline>
      <line x1="12" x2="12" y1="15" y2="3"></line>
    </svg>
  `;
  const sessionDeleteIcon = `
    <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">
      <path d="M3 6h18"></path>
      <path d="M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6"></path>
      <path d="M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"></path>
      <line x1="10" x2="10" y1="11" y2="17"></line>
      <line x1="14" x2="14" y1="11" y2="17"></line>
    </svg>
  `;
  let lastSelectedRow = null;
  let messageDeleteInFlight = false;
  let scanTimer = 0;
  let initialScanHandle = 0;
  let initialScanUsesIdleCallback = false;
  let scanDeadline = 0;
  const scanDebounceMs = 60;
  const maxScanLatencyMs = 250;
  const sidebarTitleCache = new Map();
  let watcherWakeTimer = 0;
  let completionReconcileInFlight = false;
  let completionNextReconcileAt = 0;
  let completionReconcileSessionId = "";
  let completionCandidateSessionId = "";
  let completionReconcileCheckTimer = 0;
  let sidebarActionTooltipTimer = 0;
  let sidebarActionTooltipAnchor = null;
  let threadUpdatedAtFetchTimer = 0;
  let threadUpdatedAtFetchInFlight = false;
  const threadUpdatedAtCache = new Map();
  const threadWorkStateByRow = new WeakMap();
  // 同一主机和会话可出现在多个列表中。运行状态统一维护，行记录只保留
  // 原生状态观测，不能用已显示的置顶标记恢复上一轮任务。
  const threadRunningStateByCacheKey = new Map();
  const threadRunningRecheckTimers = new Map();
  const projectRunningRecoveryClickedAt = new WeakMap();
  const threadUpdatedAtRequestedAt = new Map();
  const pendingThreadUpdatedAtRefs = new Map();
  const threadUpdatedAtRows = new Set();
  const hardDeletedMessageKeys = new Set();
  const messageSelectButtons = new WeakMap();
  const messageLogicalAnchorByRow = new WeakMap();
  const messageLogicalRowsByAnchor = new WeakMap();
  const messageLogicalGroupIdsByKey = new Map();
  const selectedLogicalMessageIdsByKey = new Map();
  const conversationTurnSelector = "[data-turn-key]";
  const sessionIdentityAttributes = [
    "data-above-composer-conversation-id",
  ];
  const sessionIdentitySelector = sessionIdentityAttributes
    .map((attribute) => `[${attribute}]`)
    .join(", ");
  const sidebarScanRootSelector = [
    "header",
    "nav",
    "[data-app-action-sidebar-section]",
    "[data-app-action-sidebar-thread-row]",
    "[data-app-action-sidebar-project-row]",
    "[data-app-action-sidebar-project-list-id]",
  ].join(", ");
  const sidebarThreadRowSelector = "[data-app-action-sidebar-thread-row]";
  const sidebarArchiveThreadIdAttribute = "data-sidebar-archive-thread-id";
  const sidebarProjectListSelector = "[data-app-action-sidebar-project-list-id]";
  const sidebarProjectShowAllAttribute = "data-app-action-sidebar-project-show-all";
  const taskListSectionHeadings = new Set([
    "task",
    "tasks",
    "recent",
    "recents",
    "chat",
    "chats",
    "任务",
    "任務",
    "最近",
    "聊天",
    "對話",
  ]);
  const threadRunningLossGraceMs = 2_000;
  const threadTimestampRefreshIntervalMs = 60_000;
  // 桥接应答丢失（如注入重试期间桥接被重装）时不能永久占住 inFlight，
  // 一次超时置失败后按常规周期重试即可。
  const threadTimestampFetchTimeoutMs = 10_000;
  const completedTaskReconcileIntervalMs = 15_000;
  // getSessionId() reads layout (getClientRects); calling it inside every
  // mutation batch forced a synchronous reflow per streamed chunk.
  const completionReconcileMutationDelayMs = 1_000;
  const threadTimestampBridgePath = "/session/timestamps";
  const maxPendingThreadTimestampRefs = 200;
  const fallbackSessionExportMaxBytes = 64 * 1024 * 1024;
  const maxSessionCacheEntries = 2_048;
  const maxHardDeletedMessageKeys = 10_000;
  const maxPendingScanRoots = 64;
  const maxIncrementalScanRootsPerFlush = 8;
  const maxIncrementalScanDurationMs = 8;
  const maxIncrementalMutationRecordsPerBatch = 512;
  const maxIncrementalNodesPerBatch = 256;
  const maxDeferredMutationTasks = 2_048;
  const maxDeferredMutationBatches = 64;
  const maxDeferredMutationNodes = 16_384;
  const maxCriticalMutationProbeNodes = 16;
  const maxAdjacentMessageSelectionRows = 9;
  const maxMessageLogicalGroupKeys = 4_096;
  const maxSelectedLogicalMessageKeys = 2_048;
  const projectRunningRecoveryClickCooldownMs = 1_000;
  const rememberBoundedMapValue = (cache, key, value, limit = maxSessionCacheEntries) => {
    cache.delete(key);
    cache.set(key, value);
    while (cache.size > limit) {
      cache.delete(cache.keys().next().value);
    }
  };
  const rememberBoundedSetValue = (set, value, limit) => {
    set.delete(value);
    set.add(value);
    while (set.size > limit) {
      set.delete(set.values().next().value);
    }
  };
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
    return Promise.resolve({ status: "failed", message: "Codey bridge unavailable" });
  };

  const normalizeThreadSessionId = (value) => (
    String(value || "").trim().replace(/^local:/, "")
  );

  const isCanonicalThreadSessionId = (value) => (
    /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(value)
  );

  const isRenderedSessionElement = (element) => (
    element instanceof HTMLElement
    && element.getClientRects().length > 0
  );

  const visibleSessionElement = (selector) => {
    const first = document.querySelector(selector);
    if (isRenderedSessionElement(first)) return first;
    return [...document.querySelectorAll(selector)].find(isRenderedSessionElement);
  };

  const visibleSessionIdentityValue = () => {
    // Codex keeps inactive conversations mounted. Query the combined selector
    // once, then apply the attribute order only to visible candidates.
    let candidates = [...(document.querySelectorAll?.(sessionIdentitySelector) || [])];
    if (!candidates.length) {
      // A few test DOMs and older renderer shims do not implement compound
      // selector matching. Keep the production fast path and fall back per
      // attribute so a visible session switch still invalidates the interval.
      candidates = sessionIdentityAttributes.flatMap((attribute) => {
        const selector = `[${attribute}]`;
        const first = document.querySelector?.(selector);
        const all = [...(document.querySelectorAll?.(selector) || [])];
        return first && !all.includes(first) ? [first, ...all] : all;
      });
    }
    const visibleCandidates = candidates.filter(isRenderedSessionElement);
    for (const attribute of sessionIdentityAttributes) {
      const value = visibleCandidates
        .find((element) => element.hasAttribute?.(attribute))
        ?.getAttribute(attribute);
      if (value) return normalizeThreadSessionId(value);
    }
    return "";
  };

  const sessionIdentityCandidate = () => {
    const identity = visibleSessionIdentityValue();
    if (!identity.startsWith("client-new-thread:")) return identity;
    // 切换会话时，侧栏可能仍选中上一条会话。
    return sessionIdFromActiveThread(identity) || identity;
  };

  const getSessionId = () => {
    const sessionId = sessionIdentityCandidate() || sessionIdFromActiveThread();
    if (sessionId) return sessionId;
    const match = location.pathname.match(/\/local\/([A-Za-z0-9_-]+)/);
    if (match) return match[1];
    return new URLSearchParams(location.search).get("conversation_id") || new URLSearchParams(location.search).get("session_id") || "";
  };

  const sidebarTitles = (root = document) => queryWithin(root,
    "[data-app-action-sidebar-thread-id][data-app-action-sidebar-thread-title]",
  ).map((thread) => ({
    sessionId: String(thread.getAttribute("data-app-action-sidebar-thread-id") || "").replace(/^local:/, "").trim(),
    title: String(thread.getAttribute("data-app-action-sidebar-thread-title") || "").trim(),
  })).filter(({ sessionId, title }) => sessionId && title);

  const getSessionTitle = (sessionId) => {
    const normalizedSessionId = String(sessionId || "").replace(/^local:/, "");
    return sidebarTitleCache.get(normalizedSessionId)
      || sidebarTitles().find((thread) => thread.sessionId === normalizedSessionId)?.title
      || "";
  };

  const syncSidebarTitles = (root = document) => {
    if (disposed) return;
    const titles = sidebarTitles(root).filter(({ sessionId, title }) => (
      sidebarTitleCache.get(sessionId) !== title
    ));
    if (!titles.length) return;
    const previousTitles = titles.map(({ sessionId }) => (
      [sessionId, sidebarTitleCache.get(sessionId)]
    ));
    titles.forEach(({ sessionId, title }) => (
      rememberBoundedMapValue(sidebarTitleCache, sessionId, title)
    ));
    void callBridge("/session/titles", { titles })
      .then((result) => {
        if (disposed) return;
        if (result?.status !== "failed") return;
        previousTitles.forEach(([sessionId, previousTitle], index) => {
          if (sidebarTitleCache.get(sessionId) !== titles[index].title) return;
          if (previousTitle === undefined) sidebarTitleCache.delete(sessionId);
          else rememberBoundedMapValue(sidebarTitleCache, sessionId, previousTitle);
        });
      })
      .catch(() => {
        if (disposed) return;
        previousTitles.forEach(([sessionId, previousTitle], index) => {
          if (sidebarTitleCache.get(sessionId) !== titles[index].title) return;
          if (previousTitle === undefined) sidebarTitleCache.delete(sessionId);
          else rememberBoundedMapValue(sidebarTitleCache, sessionId, previousTitle);
        });
      });
  };

  const wakeSessionWatcher = () => {
    if (disposed || document.visibilityState === "hidden" || watcherWakeTimer) return;
    void callBridge("/session/wake-watcher").catch(() => {});
    watcherWakeTimer = window.setTimeout(() => {
      watcherWakeTimer = 0;
    }, 30_000);
  };

  const wakeSessionWatcherFromKey = (event) => {
    if (event.key === "Enter" && !event.isComposing && event.keyCode !== 229) wakeSessionWatcher();
  };

  // Codex 已在提问卡和中断快捷键中识别 isComposing 和 229（#11026、#20767）。
  // 仅补充缺少组合标记的按键，以及组合结束后紧随的第一次确认或取消。
  // #59463：听写时回车转录并发送，保留停止听写按钮和弹窗的原生行为。
  const imePostCompositionGuardMs = 60;
  const editableKeyTargetSelector = [
    "input",
    "textarea",
    ".ProseMirror",
    "[contenteditable='true']",
    "[contenteditable='plaintext-only']",
    "[role='textbox']",
  ].join(", ");
  const dictationRecordingControlsSelector = "[data-dictation-recording-controls]";
  const dictationSubmitLabelPattern = /^(?:transcribe and send|send dictated message|finish dictation and submit|end voice input and submit|转录并发送|结束语音输入并提交|发送语音输入的消息|轉錄並傳送|結束語音輸入並提交|結束聽寫並提交|傳送語音輸入的訊息|傳送聽寫內容)$/i;
  const dictationStopInsertLabelPattern = /^(?:stop dictation|停止听写|停止聽寫|停止口述)$/i;
  const dictationSubmitReactIds = new Set([
    "composer.dictation.submit.aria",
    "composer.dictation.submitInput",
    "whisperModeControls.sendDictationTooltip",
  ]);
  const dictationStopReactIds = new Set([
    "composer.dictation.cancel.aria",
    "composer.dictation.cancel.tooltip",
  ]);
  const dictationAbortReactIds = new Set([
    "composer.dictation.abort",
    "composer.dictation.abortTranscription",
    "composer.dictation.cancelComment",
  ]);
  let imeComposingTarget = null;
  let imeCompositionEndedTarget = null;
  let imeCompositionEndedAt = 0;

  const resolveEditableKeyTarget = (target) => {
    const candidate = target instanceof HTMLElement
      ? target
      : target?.parentElement instanceof HTMLElement
        ? target.parentElement
        : document.activeElement instanceof HTMLElement
          ? document.activeElement
          : null;
    if (!candidate) return null;
    if (candidate.isContentEditable === true) {
      return candidate.closest?.(".ProseMirror, [contenteditable='true'], [contenteditable='plaintext-only'], [role='textbox']") || candidate;
    }
    return candidate.closest?.(editableKeyTargetSelector) || null;
  };

  const handleWindowCompositionStart = (event) => {
    imeComposingTarget = resolveEditableKeyTarget(event?.target);
    imeCompositionEndedTarget = null;
  };

  const handleWindowCompositionEnd = (event) => {
    const editable = resolveEditableKeyTarget(event?.target) || imeComposingTarget;
    imeComposingTarget = null;
    imeCompositionEndedTarget = editable;
    imeCompositionEndedAt = Date.now();
  };

  const collectMatchingElements = (selector) => Array.from(document.querySelectorAll(selector));

  const isVisibleDictationElement = (element) => (
    element instanceof HTMLElement
    && element.isConnected !== false
    && !element.closest?.("[hidden], [inert], [aria-hidden='true']")
  );

  const normalizedAriaLabel = (element) => String(
    element?.getAttribute?.("aria-label") || "",
  ).replace(/\s+/g, " ").trim();

  const dictationActionRoleFromFiber = (button) => {
    const label = normalizedAriaLabel(button);
    if (!label) return "";
    let fiber = reactFiberFromElement(button);
    for (let depth = 0; fiber && depth < 5; depth += 1, fiber = fiber.return) {
      const props = fiber.memoizedProps;
      if (!props || typeof props !== "object") continue;
      if (props.primaryAction && props.stopAction) {
        const primaryLabel = String(props.primaryAction.ariaLabel || "").replace(/\s+/g, " ").trim();
        const stopLabel = String(props.stopAction.ariaLabel || "").replace(/\s+/g, " ").trim();
        if (primaryLabel && label === primaryLabel && label !== stopLabel) return "submit";
        if (stopLabel && label === stopLabel && label !== primaryLabel) return "stop";
      }
    }
    return "";
  };

  const isDictationStopInsertButton = (button) => {
    if (!(button instanceof HTMLElement)) return false;
    if (button.getAttribute?.("data-dictation-button") === "dictating") return true;
    if (
      reactInternalGraphIncludes(
        button,
        (value) => dictationStopReactIds.has(value),
        { ancestorDepth: 4, maxDepth: 6 },
      )
    ) {
      return true;
    }
    if (dictationActionRoleFromFiber(button) === "stop") return true;
    const label = normalizedAriaLabel(button);
    return Boolean(label && dictationStopInsertLabelPattern.test(label));
  };

  const isDictationSubmitButton = (button) => {
    if (!isVisibleDictationElement(button)) return false;
    if (isDictationStopInsertButton(button)) return false;
    if (
      reactInternalGraphIncludes(
        button,
        (value) => dictationSubmitReactIds.has(value),
        { ancestorDepth: 4, maxDepth: 6 },
      )
    ) {
      return true;
    }
    if (dictationActionRoleFromFiber(button) === "submit") return true;
    const label = normalizedAriaLabel(button);
    return Boolean(label && dictationSubmitLabelPattern.test(label));
  };

  const isNonSubmitDictationControl = (button) => (
    isDictationStopInsertButton(button)
    || Boolean(button.hasAttribute?.("aria-pressed"))
    || Boolean(button.querySelector?.("canvas"))
    || reactInternalGraphIncludes(
      button,
      (value) => dictationAbortReactIds.has(value),
      { ancestorDepth: 3, maxDepth: 6 },
    )
  );

  const recordingBarProps = (bar) => {
    let fiber = reactFiberFromElement(bar);
    for (let depth = 0; fiber && depth < 4; depth += 1, fiber = fiber.return) {
      const props = fiber.memoizedProps;
      if (props && typeof props === "object" && "sendButton" in props) {
        return props;
      }
    }
    return null;
  };

  const findActiveDictationSubmitButton = () => {
    const recordingBars = collectMatchingElements(dictationRecordingControlsSelector)
      .filter((bar) => isVisibleDictationElement(bar));
    for (const bar of recordingBars) {
      // 评论编辑器提供 onSubmitRecording，交给原生回车处理，避免误点保存或提交。
      const props = recordingBarProps(bar);
      if (typeof props?.onSubmitRecording === "function" || (props && !props.sendButton)) continue;
      const buttons = queryWithin(bar, "button, [role=button]")
        .filter((candidate) => isVisibleDictationElement(candidate));
      const directMatch = buttons.find((candidate) => isDictationSubmitButton(candidate));
      if (directMatch) return directMatch;

      const stopIndex = buttons.findIndex((candidate) => isDictationStopInsertButton(candidate));
      if (stopIndex >= 0) {
        for (let index = buttons.length - 1; index > stopIndex; index -= 1) {
          if (!isNonSubmitDictationControl(buttons[index])) return buttons[index];
        }
      } else if (props?.sendButton && buttons.length >= 2) {
        const trailing = buttons[buttons.length - 1];
        if (!isNonSubmitDictationControl(trailing)) return trailing;
      }
    }
    // 独立听写条的提交按钮始终带 aria-busy。普通回车无需逐个检查侧栏和对话按钮的 React 属性。
    for (const candidate of document.querySelectorAll("button[aria-label][aria-busy]")) {
      if (!candidate.closest(dictationRecordingControlsSelector) && isDictationSubmitButton(candidate)) return candidate;
    }
    return null;
  };

  const handleWindowCaptureKeyDown = (event) => {
    if (disposed || event.isComposing || event.keyCode === 229) return;
    const { key, code } = event;
    if (key === "Shift" || key === "Control" || key === "Alt" || key === "Meta") return;
    const ended = imeCompositionEndedTarget;
    imeCompositionEndedTarget = null;
    if (imeComposingTarget || ended) {
      const action = key === "Process" || key === "Unidentified" ? code : key;
      if (action !== "Enter" && action !== "NumpadEnter" && action !== "Escape" && action !== "Esc") return;
      const target = resolveEditableKeyTarget(event.target);
      const elapsed = Date.now() - imeCompositionEndedAt;
      if (target && (target === imeComposingTarget
        || (target === ended && elapsed >= 0 && elapsed <= imePostCompositionGuardMs))) {
        event.preventDefault();
        event.stopImmediatePropagation();
        return;
      }
    }

    if (
      key !== "Enter"
      || event.altKey
      || event.ctrlKey
      || event.metaKey
      || event.shiftKey
    ) {
      return;
    }
    const submitButton = findActiveDictationSubmitButton();
    if (!submitButton) return;
    const focusTarget = event.target instanceof HTMLElement
      ? event.target
      : document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null;
    if (focusTarget) {
      if (focusTarget === submitButton || submitButton.contains?.(focusTarget)) return;
      const focusedButton = focusTarget.closest?.("button, [role=button]");
      if (focusedButton && isDictationStopInsertButton(focusedButton)) return;
      const modal = focusTarget.closest?.("dialog, [role='dialog'], [role='alertdialog'], [aria-modal='true']");
      if (modal && !modal.contains?.(submitButton)) return;
    }
    event.preventDefault?.();
    event.stopPropagation?.();
    event.stopImmediatePropagation?.();
    if (
      !event.repeat
      && !submitButton.disabled
      && submitButton.getAttribute?.("aria-busy") !== "true"
    ) {
      submitButton.click?.();
    }
  };

  const normalizeMessageId = (value) => {
    const normalized = String(value || "").trim();
    const turnMarker = ":turn:";
    const markerIndex = normalized.lastIndexOf(turnMarker);
    return markerIndex >= 0
      ? normalized.slice(markerIndex + turnMarker.length).trim()
      : normalized;
  };

  const usableMessageId = (value) => {
    const normalized = normalizeMessageId(value);
    if (!normalized || normalized === "conversation-turn") return "";
    return normalized;
  };

  const reactStateKeys = (element) => Object.keys(element).filter((key) => (
    key.startsWith("__reactFiber")
    || key.startsWith("__reactProps")
  ));

  const reactFiberFromElement = (element) => {
    if (typeof window.__codeySharedRuntime?.reactFiberFor === "function") {
      return window.__codeySharedRuntime.reactFiberFor(element);
    }
    if (!(element instanceof HTMLElement)) return null;
    const key = Object.keys(element).find((candidate) => candidate.startsWith("__reactFiber$"));
    return key ? element[key] : null;
  };

  const reactInternalGraphIncludes = (element, predicate, options = {}) => {
    if (!element || typeof predicate !== "function") return false;
    if (typeof window.__codeySharedRuntime?.reactInternalGraphIncludes === "function") {
      try {
        return Boolean(
          window.__codeySharedRuntime.reactInternalGraphIncludes(element, predicate, options),
        );
      } catch {
        return false;
      }
    }
    const defaultIgnored = ["return", "child", "sibling", "stateNode", "_owner", "alternate", "_store", "ref"];
    const ignoredKeys = options.ignoredKeys instanceof Set
      ? options.ignoredKeys
      : new Set(options.ignoredKeys || defaultIgnored);
    const ancestorIgnoredKeys = options.ancestorIgnoredKeys instanceof Set
      ? options.ancestorIgnoredKeys
      : options.ancestorIgnoredKeys
        ? new Set(options.ancestorIgnoredKeys)
        : ignoredKeys;
    const maxDepth = Number.isFinite(options.maxDepth) ? options.maxDepth : 7;
    const ancestorDepth = Number.isFinite(options.ancestorDepth)
      ? Math.max(0, options.ancestorDepth)
      : 0;
    const graphMatches = (rootValue, keysToIgnore) => {
      const seen = new WeakSet();
      const visit = (current, depth) => {
        if (typeof current === "string") return Boolean(predicate(current));
        if (
          !current
          || typeof current !== "object"
          || depth > maxDepth
          || seen.has(current)
        ) return false;
        if (current instanceof HTMLElement || current === window || current === document) return false;
        seen.add(current);
        let entries;
        try {
          entries = Object.entries(current);
        } catch {
          return false;
        }
        for (const [key, child] of entries) {
          if (keysToIgnore.has(key)) continue;
          if (visit(child, depth + 1)) return true;
        }
        return false;
      };
      return visit(rootValue, 0);
    };
    return reactStateKeys(element).some((key) => {
      let internal;
      try {
        internal = element[key];
      } catch {
        return false;
      }
      if (!internal || typeof internal !== "object") return false;
      try {
        if (graphMatches(internal.memoizedProps ?? internal, ignoredKeys)) return true;
        let ancestor = ancestorDepth > 0 ? internal.return : null;
        for (let depth = 0; ancestor && depth < ancestorDepth; depth += 1) {
          if (graphMatches(ancestor.memoizedProps, ancestorIgnoredKeys)) return true;
          ancestor = ancestor.return;
        }
        return false;
      } catch {
        return false;
      }
    });
  };

  const ignoredReactFiberTraversalKeys = new Set([
    "child",
    "sibling",
    "stateNode",
    "_owner",
    "alternate",
    "_store",
    "ref",
  ]);

  const messageIdFromReactState = (element) => {
    const visited = new WeakSet();
    const stack = reactStateKeys(element).map((key) => ({
      value: element[key],
      depth: 0,
      path: key.toLowerCase(),
    }));
    const candidates = [];
    const addCandidate = (value, score) => {
      const messageId = usableMessageId(value);
      if (messageId) candidates.push({ messageId, score });
    };
    let scanned = 0;
    while (stack.length && candidates.length < 32 && scanned < 240) {
      const { value, depth, path } = stack.pop();
      if (!value || typeof value !== "object" || visited.has(value) || depth > 7) continue;
      if (value instanceof HTMLElement || value === window || value === document) continue;
      visited.add(value);
      scanned += 1;
      for (const key of Object.keys(value).slice(0, 80)) {
        if (ignoredReactFiberTraversalKeys.has(key)) continue;
        let child;
        try {
          child = value[key];
        } catch {
          continue;
        }
        const loweredKey = key.toLowerCase();
        const nextPath = `${path}.${loweredKey}`;
        const keyLooksLikeTurnId = /^(turnkey|turn_key|turnid|turn_id)$/.test(loweredKey);
        const keyLooksLikeMessageId = /^(messageid|message_id|itemid|item_id)$/.test(loweredKey);
        const genericIdScore = path.includes("turn")
          ? 4
          : /(message|item)/.test(path)
            ? 2
            : /(response|entry)/.test(path)
              ? 1
              : 0;
        if (typeof child === "string" || typeof child === "number") {
          if (keyLooksLikeTurnId) addCandidate(child, 5, true);
          else if (keyLooksLikeMessageId) addCandidate(child, 3);
          else if (loweredKey === "id" && genericIdScore) {
            addCandidate(child, genericIdScore, path.includes("turn"));
          } else if (loweredKey === "key" && genericIdScore) {
            addCandidate(child, genericIdScore, path.includes("turn"));
          }
          continue;
        }
        if (child && typeof child === "object") {
          stack.push({ value: child, depth: depth + 1, path: nextPath });
        }
      }
    }
    candidates.sort((left, right) => right.score - left.score);
    return candidates[0]?.messageId || "";
  };

  const normalizedTurnStatus = (value) => String(value || "")
    .trim()
    .replace(/[_\s-]+/g, "")
    .toLowerCase();

  const metadataFromReactTurnEntry = (entry, expectedMessageId) => {
    if (!entry || typeof entry !== "object") return null;
    const turn = entry.turn;
    if (!turn || typeof turn !== "object") return null;
    const candidateMessageId = usableMessageId(
      entry.turnId
      || entry.turnKey
      || turn.turnId
      || turn.turnKey
      || turn.id
      || "",
    );
    if (candidateMessageId !== expectedMessageId) return null;
    const items = Array.isArray(turn.items) ? turn.items : null;
    const status = normalizedTurnStatus(turn.status || entry.status);
    if (!items && !status) return null;
    return {
      hasUserMessage: items?.length
        ? items.some((item) => item?.type === "userMessage")
        : null,
      status,
    };
  };

  const messageTurnMetadataFromReactState = (element, messageId) => {
    const expectedMessageId = usableMessageId(messageId);
    if (!expectedMessageId) {
      return {
        hasUserMessage: null,
        status: "",
      };
    }
    for (const key of reactStateKeys(element)) {
      const reactState = element[key];
      for (const target of [reactState, reactState?.return, reactState?.return?.return]) {
        if (!target || typeof target !== "object") continue;
        const directEntries = [
          target.pendingProps?.children?.props?.entry,
          target.memoizedProps?.children?.props?.entry,
          target.children?.props?.entry,
          target.pendingProps?.entry,
          target.memoizedProps?.entry,
          target.entry,
          target.pendingProps,
          target.memoizedProps,
        ];
        for (const entry of directEntries) {
          const metadata = metadataFromReactTurnEntry(entry, expectedMessageId);
          if (metadata) return metadata;
        }
      }
    }
    const visited = new WeakSet();
    const stack = reactStateKeys(element).map((key) => ({
      value: element[key],
      depth: 0,
      path: key.toLowerCase(),
    }));
    const candidates = [];
    let scanned = 0;
    while (stack.length && candidates.length < 16 && scanned < 240) {
      const { value, depth, path } = stack.pop();
      if (!value || typeof value !== "object" || visited.has(value) || depth > 7) continue;
      if (value instanceof HTMLElement || value === window || value === document) continue;
      visited.add(value);
      scanned += 1;
      const metadata = metadataFromReactTurnEntry(value, expectedMessageId);
      if (metadata) {
        const score = path.includes("pendingprops")
          ? 3
          : path.includes("__reactprops")
            ? 2
            : path.includes("memoizedprops")
              ? 1
              : 0;
        candidates.push({ ...metadata, score });
      }
      for (const key of Object.keys(value).slice(0, 80)) {
        if (ignoredReactFiberTraversalKeys.has(key)) continue;
        let child;
        try {
          child = value[key];
        } catch {
          continue;
        }
        if (child && typeof child === "object") {
          stack.push({
            value: child,
            depth: depth + 1,
            path: `${path}.${key.toLowerCase()}`,
          });
        }
      }
    }
    candidates.sort((left, right) => right.score - left.score);
    return candidates[0] || {
      hasUserMessage: null,
      status: "",
    };
  };

  const messageTurnMetadata = (row, messageId) => messageTurnMetadataFromReactState(row, messageId);

  const getMessageId = (row) => {
    const direct = ["data-turn-key", "data-id"]
      .map((key) => row.getAttribute(key)).find(Boolean);
    if (direct) return usableMessageId(direct);
    const child = row.querySelector("[data-turn-key], [data-id]");
    const childMessageId = usableMessageId(
      child?.getAttribute("data-turn-key")
      || child?.getAttribute("data-id")
      || "",
    );
    return childMessageId || messageIdFromReactState(row);
  };

  const hardDeletedMessageKey = (sessionId, messageId) => {
    const normalizedSessionId = String(sessionId || "").replace(/^local:/, "").trim();
    const normalizedMessageId = normalizeMessageId(messageId);
    return normalizedSessionId && normalizedMessageId
      ? `${normalizedSessionId}\u0000${normalizedMessageId}`
      : "";
  };

  const cachedLogicalMessageIds = (sessionId, messageId) => {
    const key = hardDeletedMessageKey(sessionId, messageId);
    const cached = key ? messageLogicalGroupIdsByKey.get(key) : null;
    if (!Array.isArray(cached) || !cached.includes(normalizeMessageId(messageId))) return [];
    return [...cached];
  };

  const forgetLogicalMessageIds = (sessionId, messageIds) => {
    const pending = [...new Set(messageIds.map(normalizeMessageId).filter(Boolean))];
    const visited = new Set();
    while (pending.length) {
      const messageId = pending.pop();
      if (!messageId || visited.has(messageId)) continue;
      visited.add(messageId);
      const key = hardDeletedMessageKey(sessionId, messageId);
      const cached = key ? messageLogicalGroupIdsByKey.get(key) : null;
      if (key) messageLogicalGroupIdsByKey.delete(key);
      if (Array.isArray(cached)) {
        cached.forEach((cachedMessageId) => {
          const normalizedMessageId = normalizeMessageId(cachedMessageId);
          if (normalizedMessageId && !visited.has(normalizedMessageId)) {
            pending.push(normalizedMessageId);
          }
        });
      }
    }
  };

  const rememberLogicalMessageIds = (sessionId, messageIds) => {
    const normalizedSessionId = String(sessionId || "").replace(/^local:/, "").trim();
    const normalizedMessageIds = [...new Set(messageIds.map(normalizeMessageId).filter(Boolean))];
    if (!normalizedSessionId || normalizedMessageIds.length < 2) return normalizedMessageIds;
    forgetLogicalMessageIds(normalizedSessionId, normalizedMessageIds);
    const cachedGroup = Object.freeze([...normalizedMessageIds]);
    normalizedMessageIds.forEach((messageId) => {
      const key = hardDeletedMessageKey(normalizedSessionId, messageId);
      if (!key) return;
      messageLogicalGroupIdsByKey.delete(key);
      messageLogicalGroupIdsByKey.set(key, cachedGroup);
    });
    while (messageLogicalGroupIdsByKey.size > maxMessageLogicalGroupKeys) {
      const oldestKey = messageLogicalGroupIdsByKey.keys().next().value;
      const oldestGroup = messageLogicalGroupIdsByKey.get(oldestKey);
      const separatorIndex = String(oldestKey || "").indexOf("\u0000");
      const oldestSessionId = separatorIndex > 0 ? oldestKey.slice(0, separatorIndex) : "";
      if (oldestSessionId && Array.isArray(oldestGroup)) {
        oldestGroup.forEach((messageId) => {
          messageLogicalGroupIdsByKey.delete(hardDeletedMessageKey(oldestSessionId, messageId));
        });
      } else {
        messageLogicalGroupIdsByKey.delete(oldestKey);
      }
    }
    return normalizedMessageIds;
  };

  const logicalMessageSelectionGroups = (sessionId) => {
    const normalizedSessionId = String(sessionId || "").replace(/^local:/, "").trim();
    if (!normalizedSessionId) return [];
    const prefix = `${normalizedSessionId}\u0000`;
    return [...selectedLogicalMessageIdsByKey.entries()]
      .filter(([key]) => key.startsWith(prefix))
      .map(([, messageIds]) => [...messageIds]);
  };

  const intersectingLogicalMessageSelections = (sessionId, messageIds) => {
    const normalizedSessionId = String(sessionId || "").replace(/^local:/, "").trim();
    const memberIds = new Set(messageIds.map(normalizeMessageId).filter(Boolean));
    if (!normalizedSessionId || !memberIds.size) return [];
    const prefix = `${normalizedSessionId}\u0000`;
    return [...selectedLogicalMessageIdsByKey.entries()].filter(([key, selectedIds]) => (
      key.startsWith(prefix)
      && selectedIds.some((messageId) => memberIds.has(messageId))
    ));
  };

  const selectedLogicalMessageIdsForMember = (sessionId, messageId) => {
    const selections = intersectingLogicalMessageSelections(sessionId, [messageId]);
    if (!selections.length) return [];
    selections.sort((left, right) => right[1].length - left[1].length);
    return [...selections[0][1]];
  };

  const knownLogicalMessageIds = (sessionId, messageId) => {
    const cachedIds = cachedLogicalMessageIds(sessionId, messageId);
    if (cachedIds.length > 1) return cachedIds;
    const selectedIds = selectedLogicalMessageIdsForMember(sessionId, messageId);
    return selectedIds.length > 1 ? selectedIds : [];
  };

  const logicalMessageGroupIsSelected = (sessionId, messageIds) => (
    intersectingLogicalMessageSelections(sessionId, messageIds).length > 0
  );

  const rememberLogicalMessageSelection = (sessionId, messageIds, selected) => {
    const normalizedMessageIds = [...new Set(messageIds.map(normalizeMessageId).filter(Boolean))];
    const key = hardDeletedMessageKey(sessionId, normalizedMessageIds[0]);
    if (!key) return;
    intersectingLogicalMessageSelections(sessionId, normalizedMessageIds)
      .forEach(([selectedKey]) => selectedLogicalMessageIdsByKey.delete(selectedKey));
    if (!selected) {
      return;
    }
    rememberBoundedMapValue(
      selectedLogicalMessageIdsByKey,
      key,
      Object.freeze([...normalizedMessageIds]),
      maxSelectedLogicalMessageKeys,
    );
  };

  const forgetLogicalMessageSelections = (sessionId, messageIds) => {
    intersectingLogicalMessageSelections(sessionId, messageIds)
      .forEach(([key]) => selectedLogicalMessageIdsByKey.delete(key));
    const normalizedIds = new Set(messageIds.map(normalizeMessageId).filter(Boolean));
    for (const [key, group] of [...selectedLogicalMessageIdsByKey.entries()]) {
      if (
        key.startsWith("client-new-thread:")
        && group.some((id) => normalizedIds.has(normalizeMessageId(id)))
      ) {
        selectedLogicalMessageIdsByKey.delete(key);
      }
    }
  };

  const clearLogicalMessageSelections = (sessionId) => {
    const normalizedSessionId = String(sessionId || "").replace(/^local:/, "").trim();
    if (!normalizedSessionId) return;
    const prefix = `${normalizedSessionId}\u0000`;
    for (const key of selectedLogicalMessageIdsByKey.keys()) {
      if (key.startsWith(prefix) || key.startsWith("client-new-thread:")) {
        selectedLogicalMessageIdsByKey.delete(key);
      }
    }
  };

  const invalidateLogicalMessageGroup = (sessionId, messageIds) => {
    const normalizedMessageIds = [...new Set(messageIds.map(normalizeMessageId).filter(Boolean))];
    if (logicalMessageGroupIsSelected(sessionId, normalizedMessageIds)) {
      rememberLogicalMessageSelection(sessionId, normalizedMessageIds.slice(0, 1), true);
    }
    forgetLogicalMessageIds(sessionId, normalizedMessageIds);
  };

  const rememberHardDeletedMessages = (sessionId, messageIds) => {
    messageIds.forEach((messageId) => {
      const key = hardDeletedMessageKey(sessionId, messageId);
      if (key) {
        rememberBoundedSetValue(
          hardDeletedMessageKeys,
          key,
          maxHardDeletedMessageKeys,
        );
      }
    });
  };

  const isHardDeletedMessage = (sessionId, messageId) => (
    hardDeletedMessageKeys.has(hardDeletedMessageKey(sessionId, messageId))
  );

  const addStyle = () => {
    // 重新注入时沿用同一节点但刷新规则，新增的样式不必等页面重载。
    const style = document.getElementById(styleId) || document.createElement("style");
    style.id = styleId;
    style.textContent = `
      #${toolbarId} { -webkit-app-region: no-drag !important; position: fixed; right: 18px; top: 60px; z-index: 2147483644; display: flex; align-items: center; gap: 7px; padding: 6px 8px; border: 1px solid rgba(124, 140, 255, .44); border-radius: 999px; background: rgba(20, 24, 36, .68); color: rgba(238, 242, 255, .94); box-shadow: 0 8px 24px rgba(0,0,0,.18); backdrop-filter: blur(10px); font: 12px/1 system-ui, sans-serif; }
      #${toolbarId}[hidden] { display: none; }
      #${toolbarId} button { border: 1px solid rgba(120, 140, 180, .34); border-radius: 999px; padding: 4px 8px; background: rgba(40, 50, 70, .48); color: inherit; cursor: pointer; font: 12px/1 system-ui, sans-serif; }
      #${toolbarId} button[data-danger] { border-color: rgba(248, 113, 113, .68); background: rgba(185, 28, 28, .42); color: #fff1f2; font-weight: 650; }
      .${selectedClass} { border-radius: 18px; box-sizing: border-box !important; outline: none !important; }
      .${selectedClass}::before { content: ""; position: absolute; inset: 0 -12px; z-index: 29; box-sizing: border-box; border: 3px solid #7c8cff; border-radius: 18px; pointer-events: none; }
      .${selectedClass}[data-codey-selected-previous="true"]::before { top: -12px; border-top: 0; border-top-left-radius: 0; border-top-right-radius: 0; }
      .${selectedClass}[data-codey-selected-next="true"]::before { bottom: -12px; border-bottom: 0; border-bottom-left-radius: 0; border-bottom-right-radius: 0; }
      [data-codey-message-id] { overflow: visible !important; }
      [data-codey-message-select] { -webkit-app-region: no-drag !important; position: absolute; left: -48px; top: 8px; z-index: 30; display: grid; place-items: center; width: 24px; height: 24px; border: 1px solid rgba(139, 151, 255, .42); border-radius: 999px; padding: 0; background: rgba(22, 26, 39, .66); color: #dce2ff; cursor: pointer; font: 700 13px/1 system-ui, sans-serif; opacity: .24; pointer-events: auto !important; transition: opacity .15s ease, background .15s ease, transform .15s ease; }
      [data-codey-message-row]:hover > [data-codey-message-select], [data-codey-message-select]:focus-visible, [data-codey-message-select][aria-pressed="true"] { opacity: 1; }
      [data-codey-message-select]:hover { transform: scale(1.06); }
      [data-codey-message-select][aria-pressed="true"] { background: #5968de; border-color: #a5aeff; color: white; }
      @media (max-width: 760px) { [data-codey-message-select] { left: 4px; top: -34px; } }
      #${toastId} { -webkit-app-region: no-drag !important; position: fixed; right: 20px; bottom: 22px; z-index: 2147483645; max-width: 360px; border: 1px solid rgba(124, 140, 255, .4); border-radius: 11px; padding: 10px 13px; background: rgba(20, 24, 36, .97); color: #eef2ff; box-shadow: 0 12px 36px rgba(0,0,0,.4); font: 12px/1.45 system-ui, sans-serif; }
      #${toastId}[data-tone="error"] { border-color: rgba(248, 113, 113, .6); color: #fecaca; }
      [data-app-action-sidebar-thread-id][data-app-action-sidebar-thread-title],
      [data-app-action-sidebar-project-row][data-app-action-sidebar-project-id] { position: relative; }
      :where([data-codey-message-row]) { position: relative; }
      [data-codey-hard-deleted="true"] { display: none !important; }
      [data-app-action-sidebar-thread-row] [${threadUpdatedAtAttribute}] { display: block; flex: 0 0 auto; min-width: 26px; margin-inline-start: auto; color: inherit; font: 400 12px/16px system-ui, sans-serif; font-variant-numeric: tabular-nums; letter-spacing: 0; text-align: end; opacity: .52; pointer-events: none; white-space: nowrap; }
      [data-app-action-sidebar-thread-row]:hover [${threadUpdatedAtAttribute}],
      [data-app-action-sidebar-thread-row]:has(:focus-visible) [${threadUpdatedAtAttribute}] { opacity: 0; }
      [role="list"] > [${threadRunningAttribute}="true"],
      [data-app-action-sidebar-project-list-id] > [${threadRunningAttribute}="true"] { order: -1 !important; }
      [${sessionExportAttribute}], [${tasksImportAttribute}], [${batchExportAttribute}], [${sessionDeleteAttribute}] { -webkit-app-region: no-drag !important; flex: 0 0 auto; pointer-events: auto !important; }
      [${projectImportAttribute}] { -webkit-app-region: no-drag !important; position: absolute; top: 50%; right: 62px; z-index: 35; flex: 0 0 auto; transform: translateY(-50%); opacity: 0; pointer-events: auto !important; transition: opacity .15s ease; }
      [data-app-action-sidebar-project-row][data-app-action-sidebar-project-id]:hover > [${projectImportAttribute}],
      [${projectImportAttribute}]:focus-visible,
      [${projectImportAttribute}][data-busy="true"] { opacity: .9; }
      [${projectImportAttribute}]:hover { opacity: 1 !important; }
      [data-codey-session-action-row] { display: inline-flex !important; align-items: center !important; flex: 0 0 auto !important; flex-flow: row nowrap !important; gap: 1px !important; width: auto !important; min-width: max-content !important; white-space: nowrap !important; }
      #codey-batch-export { -webkit-app-region: no-drag; box-sizing: border-box; width: min(480px, 94vw); max-height: 85vh; margin: auto; border: 1px solid #8884; border-radius: 16px; padding: 20px; color: CanvasText; background: Canvas; box-shadow: 0 18px 72px #0003; font: 14px/1.5 system-ui, sans-serif; }
      #codey-batch-export::backdrop { background: #10141d66; }
      #codey-batch-export h2 { margin: 0; font-size: 18px; font-weight: 650; }
      #codey-batch-export p { margin: 5px 0 16px; opacity: .72; font-size: 13px; }
      #codey-batch-export .codey-batch-export-controls, #codey-batch-export footer { display: flex; align-items: center; gap: 10px; }
      #codey-batch-export input[type=search] { flex: 1; min-width: 0; border: 1px solid #8886; border-radius: 9px; padding: 7px 10px; color: inherit; background: color-mix(in srgb, CanvasText 5%, Canvas); }
      #codey-batch-export input[type=checkbox] { width: 16px; height: 16px; accent-color: #5968de; }
      #codey-batch-export section { overflow: auto; max-height: 42vh; margin: 12px 0; }
      #codey-batch-export [hidden] { display: none !important; }
      #codey-batch-export label { display: flex; align-items: center; gap: 10px; padding: 8px 6px; border-radius: 6px; cursor: pointer; }
      #codey-batch-export label:hover { background: #8882; }
      #codey-batch-export label span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
      #codey-batch-export small { margin-left: auto; max-width: 52%; flex-shrink: 0; overflow-wrap: anywhere; }
      #codey-batch-export small[data-warning] { color: light-dark(#a04100, #ffb377); }
      #codey-batch-export footer { padding-top: 12px; border-top: 1px solid #8884; }
      #codey-batch-export footer span { margin-right: auto; font-size: 13px; overflow-wrap: anywhere; }
      #codey-batch-export button { padding: 6px 12px; cursor: pointer; border: 1px solid #8885; border-radius: 9px; white-space: nowrap; color: inherit; background: #8882; }
      #codey-batch-export footer button:last-child { border-color: CanvasText; color: Canvas; background: CanvasText; font-weight: 600; }
      #codey-batch-export button:disabled { opacity: .45; cursor: default; }
      #${sidebarActionTooltipId} { position: fixed; z-index: 2147483647; max-width: min(20rem, calc(100vw - 16px)); pointer-events: none; }
      [data-codey-pet-control-blocked="true"] { display: none !important; pointer-events: none !important; }
    `;
    if (!style.isConnected) document.documentElement.appendChild(style);
  };

  // 宿主模式删除后要让宿主丢弃并重新载入会话，视图会短暂清空再重建。重载期间用
  // 当前画面的静态副本盖住对话区和输入框，重建完成、恢复滚动位置后再淡出。
  const reloadMaskAttribute = "data-codey-reload-mask";
  // 副本保留样式依赖的 id、类名和 data-thread-* 等属性，只去掉让扫描器把它当成
  // 真实轮次或输入框的标记；副本排在原节点之后，按 id 查找仍先命中原节点。
  const reloadMaskStrippedAttribute = (name, value) => (
    name === "data-turn-key"
    || name === "data-testid" || name === "contenteditable" || name.startsWith("data-app-action-")
    || (name === "role" && value === "textbox")
  );
  const opaqueBackgroundColor = (element) => {
    for (let node = element; node instanceof Element; node = node.parentElement) {
      const color = getComputedStyle(node).backgroundColor;
      if (color && color !== "transparent" && !/^rgba\([^)]*,\s*0\)$/.test(color)) return color;
    }
    return "";
  };
  const firstVisibleTurnAnchor = (scroller) => {
    const top = scroller.getBoundingClientRect().top;
    for (const row of scroller.querySelectorAll(conversationTurnSelector)) {
      const rect = row.getBoundingClientRect();
      if (rect.height > 0 && rect.bottom > top + 1) {
        return { key: row.getAttribute("data-turn-key"), offset: rect.top - top };
      }
    }
    return null;
  };
  const createConversationReloadMask = () => {
    const scroller = document.querySelector(".thread-scroll-container");
    if (!(scroller instanceof HTMLElement) || !scroller.parentElement) return null;
    const rect = scroller.getBoundingClientRect();
    if (!rect.width || !rect.height) return null;
    const background = opaqueBackgroundColor(scroller);
    const anchor = firstVisibleTurnAnchor(scroller);
    const footer = [...scroller.children].find((child) => child.hasAttribute("data-thread-scroll-footer"));
    const layers = [];
    const addLayer = (source, box, removeFooter) => {
      const layer = source.cloneNode(true);
      if (removeFooter) {
        [...layer.children].find((child) => child.hasAttribute("data-thread-scroll-footer"))?.remove();
      }
      for (const element of [layer, ...layer.querySelectorAll("*")]) {
        for (const { name, value } of [...element.attributes]) {
          if (reloadMaskStrippedAttribute(name, value)) element.removeAttribute(name);
        }
      }
      Object.assign(layer.style, {
        position: "fixed", left: `${box.left}px`, top: `${box.top}px`, width: `${box.width}px`,
        height: `${box.height}px`, margin: "0", zIndex: String(40 + layers.length), pointerEvents: "none",
        background, opacity: "1", transition: "opacity 120ms ease",
      });
      layer.setAttribute(reloadMaskAttribute, "true");
      layer.setAttribute("aria-hidden", "true");
      layer.inert = true;
      scroller.parentElement.appendChild(layer);
      // 祖先若带 transform，fixed 会相对它定位；按实际偏差校正一次。
      const placed = layer.getBoundingClientRect();
      if (Math.abs(placed.left - box.left) > 0.5 || Math.abs(placed.top - box.top) > 0.5) {
        layer.style.left = `${box.left * 2 - placed.left}px`;
        layer.style.top = `${box.top * 2 - placed.top}px`;
      }
      layers.push(layer);
      return layer;
    };
    addLayer(scroller, rect, true).scrollTop = scroller.scrollTop;
    if (footer instanceof HTMLElement) addLayer(footer, footer.getBoundingClientRect(), false);
    let released = false;
    return {
      async settle() {
        const startedAt = performance.now();
        const deadline = startedAt + 2500;
        const minSettleMs = 150;
        let lastHeight = -1;
        let stableFrames = 0;
        let wake = null;
        let wakeTimer = 0;
        let signalRaf = 0;
        let pendingRaf = 0;
        const observeRoot = () => (
          scroller.parentElement?.isConnected !== false && scroller.parentElement
            ? scroller.parentElement
            : document.body
        );
        let observed = observeRoot();
        const observer = typeof MutationObserver === "function" && observed
          ? new MutationObserver(() => {
            if (disposed || !wake) return;
            if (typeof window.requestAnimationFrame === "function") {
              if (!signalRaf) {
                signalRaf = window.requestAnimationFrame(() => {
                  signalRaf = 0;
                  wake?.();
                });
              }
            } else {
              wake();
            }
          })
          : null;
        observer?.observe(observed, { childList: true, subtree: true });
        const waitForRenderSignal = () => new Promise((resolve) => {
          let settled = false;
          const finish = () => {
            if (settled) return;
            settled = true;
            if (wakeTimer) window.clearTimeout(wakeTimer);
            wakeTimer = 0;
            if (signalRaf && typeof window.cancelAnimationFrame === "function") {
              window.cancelAnimationFrame(signalRaf);
            }
            signalRaf = 0;
            if (wake === finish) wake = null;
            resolve();
          };
          wake = finish;
          const remaining = Math.max(0, deadline - performance.now());
          wakeTimer = window.setTimeout(finish, Math.min(120, remaining));
        });
        const nextFrame = () => new Promise((resolve) => {
          const remaining = Math.max(0, deadline - performance.now());
          if (disposed || remaining <= 0) {
            resolve(false);
            return;
          }
          let settled = false;
          let fallbackTimer = 0;
          const finish = () => {
            if (settled) return;
            settled = true;
            if (fallbackTimer) window.clearTimeout(fallbackTimer);
            fallbackTimer = 0;
            if (pendingRaf && typeof window.cancelAnimationFrame === "function") {
              window.cancelAnimationFrame(pendingRaf);
            }
            pendingRaf = 0;
            resolve(!disposed && performance.now() < deadline);
          };
          if (typeof window.requestAnimationFrame === "function") {
            pendingRaf = window.requestAnimationFrame(finish);
          }
          fallbackTimer = window.setTimeout(finish, Math.min(50, remaining));
        });
        const restoreScrollAnchor = (live) => {
          const row = anchor && [...live.querySelectorAll(conversationTurnSelector)]
            .find((candidate) => candidate.getAttribute("data-turn-key") === anchor.key);
          if (row) {
            live.scrollTop += row.getBoundingClientRect().top - live.getBoundingClientRect().top - anchor.offset;
          }
        };
        try {
          while (!disposed && performance.now() < deadline) {
            const nextObserved = observeRoot();
            if (observer && nextObserved && nextObserved !== observed) {
              observer.disconnect();
              observed = nextObserved;
              observer.observe(observed, { childList: true, subtree: true });
            }
            const live = document.querySelector(`.thread-scroll-container:not([${reloadMaskAttribute}])`);
            if (!live?.querySelector(conversationTurnSelector)) {
              lastHeight = -1;
              stableFrames = 0;
              await waitForRenderSignal();
              continue;
            }
            const height = live.scrollHeight;
            if (height === lastHeight) stableFrames += 1;
            else stableFrames = 0;
            lastHeight = height;
            if (performance.now() - startedAt >= minSettleMs && stableFrames >= 2) {
              const frameReady = await nextFrame();
              if (!frameReady) return;
              const latest = document.querySelector(`.thread-scroll-container:not([${reloadMaskAttribute}])`);
              if (latest?.querySelector(conversationTurnSelector) && latest.scrollHeight === height) {
                restoreScrollAnchor(latest);
                return;
              }
              stableFrames = 0;
              continue;
            }
            await waitForRenderSignal();
          }
        } finally {
          observer?.disconnect();
          if (wakeTimer) window.clearTimeout(wakeTimer);
          if (signalRaf && typeof window.cancelAnimationFrame === "function") {
            window.cancelAnimationFrame(signalRaf);
          }
          if (pendingRaf && typeof window.cancelAnimationFrame === "function") {
            window.cancelAnimationFrame(pendingRaf);
          }
          wake = null;
        }
      },
      release() {
        if (released) return;
        released = true;
        for (const layer of layers) layer.style.opacity = "0";
        window.setTimeout(() => layers.forEach((layer) => layer.remove()), 140);
      },
    };
  };

  const logicalAnchorForMessageRow = (row) => messageLogicalAnchorByRow.get(row) || row;

  const logicalRowsForMessageRow = (row) => {
    const anchor = logicalAnchorForMessageRow(row);
    const groupedRows = messageLogicalRowsByAnchor.get(anchor);
    return Array.isArray(groupedRows) && groupedRows.length ? groupedRows : [anchor];
  };

  const logicalMessageIdsForRow = (row) => {
    const anchor = logicalAnchorForMessageRow(row);
    let storedIds = [];
    try {
      const parsed = JSON.parse(anchor.dataset.codeyMessageIds || "[]");
      if (Array.isArray(parsed)) storedIds = parsed;
    } catch {
      storedIds = [];
    }
    const candidateIds = storedIds.length
      ? storedIds
      : logicalRowsForMessageRow(anchor).map((item) => item.dataset.codeyMessageId);
    return [...new Set(candidateIds.map(normalizeMessageId).filter(Boolean))];
  };

  const logicalSelectionRows = () => [...document.querySelectorAll("[data-codey-message-id]")]
    .filter(isRenderedSessionElement)
    .filter((row) => row.dataset.codeyLogicalTurn !== "continuation");

  const selectedRows = () => logicalSelectionRows()
    .filter((row) => row.classList.contains(selectedClass));

  const showRuntimeToast = (message, tone = "success") => {
    const sharedToast = window.__codeySharedRuntime?.showRuntimeToast || window.__codeyShowRuntimeToast;
    if (typeof sharedToast === "function" && sharedToast !== showRuntimeToast) {
      sharedToast(message, tone);
      return;
    }
    if (disposed) return;
    document.getElementById(toastId)?.remove();
    const toast = document.createElement("div");
    toast.id = toastId;
    toast.dataset.tone = tone;
    toast.setAttribute("role", tone === "error" ? "alert" : "status");
    toast.setAttribute("aria-live", tone === "error" ? "assertive" : "polite");
    toast.textContent = message;
    document.documentElement.appendChild(toast);
    window.setTimeout(() => toast.remove(), tone === "error" ? 8000 : 3500);
  };
  if (typeof window.__codeyShowRuntimeToast !== "function") {
    window.__codeyShowRuntimeToast = showRuntimeToast;
  }

  const stopSidebarActionEvent = (event) => {
    event.preventDefault();
    event.stopPropagation();
    event.stopImmediatePropagation?.();
  };

  // Codex 原生按钮的尺寸与前景色由 data-* 属性驱动（data-size 决定 --button-icon-size，
  // data-color/data-variant 决定次级前景色），只复制 class 会让注入按钮退回默认值、
  // 图标偏大且是纯黑，所以按参考按钮逐项复制属性，并补上内层容器。
  const inheritNativeButtonClass = (button, reference) => {
    if (!(reference instanceof HTMLElement)) return;
    const className = String(reference.getAttribute("class") || "").trim();
    if (className) button.setAttribute("class", className);
    for (const name of ["data-color", "data-variant", "data-pill", "data-uniform", "data-size", "data-icon-size"]) {
      const value = reference.getAttribute(name);
      if (value === null) button.removeAttribute(name);
      else button.setAttribute(name, value);
    }
  };

  // 原生图标统一放在 _ButtonInner 内：它负责 flex 居中，并把图标压到
  // --button-icon-size（3xs 按钮即 14px）。
  const wrapNativeButtonIcon = (button, reference) => {
    const icon = button.querySelector("svg");
    if (!icon) return;
    const template = reference instanceof HTMLElement
      ? reference.querySelector("span")
      : null;
    const inner = template instanceof HTMLElement
      ? document.createElement(template.tagName.toLowerCase())
      : document.createElement("span");
    if (template instanceof HTMLElement) {
      const innerClass = String(template.getAttribute("class") || "").trim();
      if (innerClass) inner.setAttribute("class", innerClass);
    }
    inner.appendChild(icon);
    button.appendChild(inner);
  };

  const hideSidebarActionTooltip = () => {
    if (sidebarActionTooltipTimer) {
      window.clearTimeout(sidebarActionTooltipTimer);
      sidebarActionTooltipTimer = 0;
    }
    document.getElementById(sidebarActionTooltipId)?.remove();
    if (sidebarActionTooltipAnchor?.getAttribute("aria-describedby") === sidebarActionTooltipId) {
      sidebarActionTooltipAnchor.removeAttribute("aria-describedby");
    }
    sidebarActionTooltipAnchor = null;
  };

  const scheduleSidebarActionTooltip = (button, label, delay) => {
    if (disposed) return;
    hideSidebarActionTooltip();
    sidebarActionTooltipAnchor = button;
    sidebarActionTooltipTimer = window.setTimeout(() => {
      sidebarActionTooltipTimer = 0;
      if (disposed || sidebarActionTooltipAnchor !== button) return;
      if (button.isConnected === false || button.getClientRects().length === 0) {
        hideSidebarActionTooltip();
        return;
      }
      const tooltip = document.createElement("div");
      tooltip.setAttribute("id", sidebarActionTooltipId);
      tooltip.setAttribute("role", "tooltip");
      tooltip.setAttribute("data-side", "top");
      tooltip.setAttribute(
        "class",
        "z-50 w-fit select-none text-sm whitespace-normal break-words rounded-lg border border-token-border bg-token-dropdown-background text-token-foreground px-2 py-1",
      );
      const row = document.createElement("div");
      row.setAttribute("class", "flex items-center gap-2");
      const text = document.createElement("div");
      text.setAttribute("class", "min-w-0");
      text.textContent = label;
      row.appendChild(text);
      tooltip.appendChild(row);
      document.body.appendChild(tooltip);

      const anchorRect = button.getBoundingClientRect();
      const tooltipRect = tooltip.getBoundingClientRect();
      const viewportWidth = window.innerWidth || document.documentElement.clientWidth || 1024;
      const viewportHeight = window.innerHeight || document.documentElement.clientHeight || 768;
      const left = Math.min(
        viewportWidth - tooltipRect.width - 8,
        Math.max(8, anchorRect.left + ((anchorRect.width - tooltipRect.width) / 2)),
      );
      const topAbove = anchorRect.top - tooltipRect.height - 8;
      const placeAbove = topAbove >= 8;
      const top = placeAbove
        ? topAbove
        : Math.min(viewportHeight - tooltipRect.height - 8, anchorRect.bottom + 8);
      tooltip.setAttribute("data-side", placeAbove ? "top" : "bottom");
      tooltip.style.left = `${left}px`;
      tooltip.style.top = `${Math.max(8, top)}px`;
      button.setAttribute("aria-describedby", sidebarActionTooltipId);
    }, delay);
  };

  const attachSidebarActionTooltip = (button, label) => {
    // Existing action buttons survive reinjection. Dispatch their interactions
    // through the current installation instead of reviving a disposed timer.
    const show = (delay) => window.__codeySessionToolsInstall?.tooltip?.show(button, label, delay);
    const hide = () => window.__codeySessionToolsInstall?.tooltip?.hide(button);
    const hideAll = () => window.__codeySessionToolsInstall?.tooltip?.hide();
    button.addEventListener("mouseenter", () => {
      show(400);
    });
    button.addEventListener("mouseleave", hide);
    button.addEventListener("focus", () => {
      show(0);
    });
    button.addEventListener("blur", hide);
    button.addEventListener("pointerdown", hideAll);
    button.addEventListener("click", hideAll);
  };

  const encodeBase64Bytes = (bytes) => {
    let binary = "";
    for (let offset = 0; offset < bytes.length; offset += 0x8000) {
      binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000));
    }
    return btoa(binary);
  };

  const decodeBase64Bytes = (encoded) => {
    const binary = atob(String(encoded || ""));
    const bytes = new Uint8Array(binary.length);
    for (let index = 0; index < binary.length; index += 1) {
      bytes[index] = binary.charCodeAt(index);
    }
    return bytes;
  };

  const downloadSessionFallback = (filename, chunks) => {
    const blob = new Blob(chunks, { type: "application/json;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const anchor = document.createElement("a");
    anchor.href = url;
    anchor.download = filename;
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  };

  const openSessionExportWriter = async (filename) => {
    if (typeof window.showSaveFilePicker !== "function") return null;
    const handle = await window.showSaveFilePicker({
      suggestedName: filename,
      types: [{
        description: "Codey 会话数据",
        accept: { "application/json": [".json"] },
      }],
    });
    return handle.createWritable();
  };

  const releaseSessionExport = async (transferId, action) => {
    const result = await callBridge(`/session/export/${action}`, { transferId });
    if (result?.status !== "ok") throw new Error(result?.message || "清理导出临时文件失败");
  };

  const transferSession = async (sessionId, openWriter) => {
    if (!sessionId || sessionId.startsWith("client-new-thread:")) {
      throw new Error("无法识别会话 ID");
    }
    let transferId = "";
    let writable = null;
    let filename;
    try {
      const start = await callBridge("/session/export/start", { sessionId });
      if (start?.status === "failed") {
        throw new Error(start.message || "未知错误");
      }
      if (start?.status !== "ready" || !start.transferId) throw new Error("导出准备结果不完整");
      transferId = start.transferId;
      filename = start.filename;
      if (!filename) throw new Error("导出文件名缺失");
      const exportSize = Number(start.size);
      if (!Number.isSafeInteger(exportSize) || exportSize < 0) {
        throw new Error("导出文件大小无效");
      }
      if (disposed) throw new Error("已停止导出");
      writable = await openWriter(filename);
      if (!writable && exportSize > fallbackSessionExportMaxBytes) {
        throw new Error("当前环境不支持大文件流式保存，请升级 Codex 后重试");
      }

      const fallbackChunks = [];
      let offset = 0;
      while (true) {
        if (disposed) throw new Error("已停止导出");
        const chunk = await callBridge("/session/export/chunk", {
          transferId,
          offset,
        });
        if (disposed) throw new Error("已停止导出");
        if (chunk?.status === "failed") {
          throw new Error(chunk.message || "读取导出分块失败");
        }
        if (chunk?.status !== "ok" || chunk.offset !== offset || typeof chunk.data !== "string") {
          throw new Error("导出分块结果不完整");
        }
        const bytes = decodeBase64Bytes(chunk.data);
        const nextOffset = chunk.nextOffset;
        if (
          !Number.isSafeInteger(nextOffset)
          || nextOffset !== offset + bytes.length
          || nextOffset > exportSize
          || chunk.done !== (nextOffset === exportSize)
          || (!bytes.length && !chunk.done)
        ) {
          throw new Error("导出分块偏移无效");
        }
        if (writable) await writable.write(bytes);
        else fallbackChunks.push(bytes);
        offset = nextOffset;
        if (chunk.done) break;
      }
      if (disposed) throw new Error("已停止导出");
      if (writable) await writable.close();
      else downloadSessionFallback(filename, fallbackChunks);
    } catch (error) {
      const cleanup = await Promise.allSettled([
        writable?.abort(),
        transferId && releaseSessionExport(transferId, "abort"),
      ]);
      const failed = cleanup.filter((result) => result.status === "rejected");
      if (failed.length) {
        const details = failed.map(({ reason }) => reason.message || String(reason)).join("、");
        throw new Error(`${error.message || error}，清理失败：${details}`);
      }
      throw error;
    }

    // 文件已写完。后端清理失败时保留成品，避免重试时重复导出。
    try {
      await releaseSessionExport(transferId, "finish");
    } catch {
      try {
        await releaseSessionExport(transferId, "abort");
      } catch (error) {
        return { filename, warning: `临时文件清理失败：${error.message}` };
      }
    }
    return { filename };
  };

  const exportSession = async (thread, button) => {
    const sessionId = threadSessionIdFromRow(thread);
    button.disabled = true;
    button.dataset.busy = "true";
    try {
      const { filename, warning } = await transferSession(sessionId, openSessionExportWriter);
      if (warning) showRuntimeToast(`已导出会话：${filename}，${warning}`, "error");
      else showRuntimeToast(`已导出会话：${filename}`);
    } catch (error) {
      if (error?.name !== "AbortError") {
        showRuntimeToast(`导出失败：${error instanceof Error ? error.message : String(error)}`, "error");
      }
    } finally {
      button.disabled = false;
      delete button.dataset.busy;
    }
  };

  let batchExportStop = null;
  const openBatchExport = (origin = null) => {
    if (disposed || document.getElementById("codey-batch-export")) return;
    if (typeof window.showDirectoryPicker !== "function") {
      showRuntimeToast("当前客户端不支持选择文件夹，请单击会话旁的导出按钮逐份保存", "error");
      return;
    }
    const sessions = new Map();
    for (const row of document.querySelectorAll(
      "[data-app-action-sidebar-thread-id][data-app-action-sidebar-thread-title]",
    )) {
      const id = threadSessionIdFromRow(row);
      if (!id || /^(client-new-thread|remote):/.test(id) || threadHostIdFromRow(row) !== "local") continue;
      if (!sessions.has(id)) {
        sessions.set(id, String(row.getAttribute("data-app-action-sidebar-thread-title") || id));
      }
    }
    if (!sessions.size) {
      showRuntimeToast("侧栏中没有已加载的本机会话", "error");
      return;
    }

    const dialog = document.createElement("dialog");
    dialog.id = "codey-batch-export";
    dialog.setAttribute("aria-label", "批量导出会话");
    const add = (parent, tag, content = "") => {
      const element = document.createElement(tag);
      element.textContent = content;
      parent.appendChild(element);
      return element;
    };
    add(dialog, "h2", "批量导出");
    add(dialog, "p", "选择侧栏已加载的本机会话。导出按顺序进行，每份文件都可单独导入。");
    const controls = add(dialog, "div");
    controls.className = "codey-batch-export-controls";
    const search = add(controls, "input");
    search.type = "search";
    search.value = "";
    search.placeholder = "筛选会话";
    search.setAttribute("aria-label", "筛选会话");
    const selectVisible = add(controls, "button", "全选");
    selectVisible.type = "button";
    const list = add(dialog, "section");
    const items = [];
    const initialId = origin && threadHostIdFromRow(origin) === "local"
      ? threadSessionIdFromRow(origin)
      : "";
    for (const [id, title] of sessions) {
      const label = add(list, "label");
      const checkbox = add(label, "input");
      checkbox.type = "checkbox";
      checkbox.checked = id === initialId;
      const name = add(label, "span", title);
      name.title = title;
      const result = add(label, "small");
      items.push({ checkbox, id, label, result, saved: false, title });
    }
    const empty = add(list, "p", "没有匹配的会话");
    empty.hidden = true;
    const footer = add(dialog, "footer");
    const status = add(footer, "span");
    status.setAttribute("role", "status");
    const stop = add(footer, "button", "取消");
    stop.type = "button";
    const save = add(footer, "button", "导出");
    save.type = "button";
    let busy = false;
    let stopping = false;
    const selected = () => items.filter((item) => item.checkbox.checked && !item.saved);
    const update = () => {
      const query = search.value.trim().toLocaleLowerCase();
      for (const item of items) {
        item.label.hidden = !item.title.toLocaleLowerCase().includes(query);
        item.checkbox.disabled = busy || item.saved;
      }
      const visible = items.filter((item) => !item.label.hidden && !item.saved);
      empty.hidden = items.some((item) => !item.label.hidden);
      selectVisible.disabled = busy || visible.length === 0;
      selectVisible.textContent = visible.length && visible.every((item) => item.checkbox.checked)
        ? "取消全选"
        : "全选";
      const pending = selected().length;
      search.disabled = busy;
      save.disabled = busy || pending === 0;
      save.textContent = busy ? "正在导出…" : `导出 ${pending} 份`;
      stop.textContent = busy ? "停止" : items.some((item) => item.saved) ? "完成" : "取消";
      if (!busy) {
        const saved = items.filter((item) => item.saved).length;
        status.textContent = saved ? `已保存 ${saved} / ${items.length} 份` : `侧栏已加载 ${items.length} 份`;
      }
    };
    const close = () => {
      if (busy && !disposed) {
        stopping = true;
        status.textContent = "当前文件完成后停止";
        stop.disabled = true;
        return;
      }
      dialog.close();
      dialog.remove();
      if (batchExportStop === close) batchExportStop = null;
    };
    batchExportStop = close;
    search.addEventListener("input", update);
    list.addEventListener("change", update);
    selectVisible.addEventListener("click", () => {
      const visible = items.filter((item) => !item.label.hidden && !item.saved);
      const checked = visible.some((item) => !item.checkbox.checked);
      visible.forEach((item) => { item.checkbox.checked = checked; });
      update();
    });
    stop.addEventListener("click", close);
    dialog.addEventListener("cancel", (event) => {
      event.preventDefault();
      close();
    });
    save.addEventListener("click", async () => {
      if (busy) return;
      const queue = selected();
      if (!queue.length) return;
      busy = true;
      stopping = false;
      status.textContent = "请选择保存文件夹";
      update();
      let failureCount = 0;
      let parent = null;
      let folder = null;
      let folderName = "";
      let savedCount = 0;
      let folderCleanupFailed = false;
      let fatalErrorMessage = "";
      try {
        parent = await window.showDirectoryPicker({ mode: "readwrite" });
        if (disposed || stopping) return;
        folderName = `Codey-${new Date().toISOString().slice(0, 10)}-${crypto.randomUUID()}`;
        folder = await parent.getDirectoryHandle(folderName, { create: true });
        for (const [index, item] of queue.entries()) {
          if (disposed || stopping) break;
          status.textContent = `正在保存 ${index + 1} / ${queue.length}`;
          item.result.removeAttribute("data-warning");
          item.result.textContent = "保存中";
          let createdName = "";
          try {
            const { warning } = await transferSession(item.id, async (filename) => {
              const file = await folder.getFileHandle(`${index + 1}-${filename}`, { create: true });
              createdName = file.name;
              return file.createWritable();
            });
            item.saved = true;
            savedCount += 1;
            item.checkbox.checked = false;
            item.result.textContent = warning ? `已保存，${warning}` : "已保存";
            if (warning) item.result.setAttribute("data-warning", "");
          } catch (error) {
            failureCount += 1;
            item.result.setAttribute("data-warning", "");
            item.result.textContent = error instanceof Error ? error.message : String(error);
            if (createdName) {
              try {
                await folder.removeEntry(createdName);
              } catch {
                item.result.textContent += "；未完成文件需手动清理";
              }
            }
          }
        }
      } catch (error) {
        if (parent || error?.name !== "AbortError") {
          fatalErrorMessage = error instanceof Error ? error.message : String(error);
        }
      } finally {
        if (folder && savedCount === 0) {
          try {
            await parent.removeEntry(folderName);
          } catch {
            folderCleanupFailed = true;
          }
        }
        busy = false;
        update();
        if (folderCleanupFailed) {
          status.textContent = "导出全部失败，导出文件夹未能自动清理";
        } else if (fatalErrorMessage) {
          status.textContent = fatalErrorMessage;
        } else if (failureCount) {
          status.textContent = `${failureCount} 份失败，可重新选择后重试`;
        }
        if (stopping && !disposed) close();
      }
    });
    update();
    document.body.appendChild(dialog);
    dialog.showModal();
    search.focus();
  };

  const installSessionExportButtons = (root = document) => {
    const targets = [];
    queryWithin(root,
      "[data-app-action-sidebar-thread-id][data-app-action-sidebar-thread-title]",
    ).forEach((thread) => {
      if (
        !(thread instanceof HTMLElement)
        || thread.querySelector(`[${sessionExportAttribute}]`)
      ) return;
      const sessionId = String(thread.getAttribute("data-app-action-sidebar-thread-id") || "").trim();
      if (!sessionId) return;
      const archiveControl = findArchiveControl(thread);
      if (!(archiveControl instanceof HTMLElement)) return;
      targets.push({
        archiveControl,
        thread,
      });
    });
    targets.forEach(({ archiveControl, thread }) => {
      if (archiveControl.parentElement instanceof HTMLElement && archiveControl.parentElement !== thread) {
        archiveControl.parentElement.setAttribute("data-codey-session-action-row", "true");
      }
      const button = document.createElement("button");
      button.type = "button";
      button.setAttribute(sessionExportAttribute, "true");
      button.setAttribute("aria-label", "导出会话数据");
      inheritNativeButtonClass(button, archiveControl);
      button.innerHTML = sessionExportIcon;
      wrapNativeButtonIcon(button, archiveControl);
      attachSidebarActionTooltip(button, typeof window.showDirectoryPicker === "function"
        ? "导出会话数据 · Shift + 单击批量选择" : "导出会话数据");
      ["pointerdown", "mousedown", "mouseup", "touchstart"].forEach((eventName) => {
        button.addEventListener(eventName, stopSidebarActionEvent, true);
      });
      button.addEventListener("click", (event) => {
        stopSidebarActionEvent(event);
        if (event.shiftKey && typeof window.showDirectoryPicker === "function") {
          window.__codeySessionToolsInstall?.openBatchExport(thread);
        } else {
          void window.__codeySessionToolsInstall?.exportSession(thread, button);
        }
      }, true);
      archiveControl.insertAdjacentElement("beforebegin", button);
    });
  };

  const tasksOptionsControlReactIds = new Set([
    "sidebarElectron.flatProjectSidebar.chatOptionsLabel",
    "organize-sidebar",
    "sort-sidebar",
  ]);
  const tasksOptionsControlLabelPattern = /任务侧边栏选项|聊天侧边栏选项|對話側邊欄選項|task sidebar options|chat sidebar options/i;
  const tasksNewControlReactIds = new Set([
    "sidebarElectron.newThread",
    "sidebar-new-chat",
  ]);
  const tasksNewControlLabelPattern = /新建任务|新对话|新聊天|新對話|new task|new chat/i;

  const findTasksOptionsControl = (headerControls) => (
    headerControls.find((control) => control.getAttribute("aria-haspopup") === "menu")
    || headerControls.find((control) => reactInternalGraphIncludes(
      control,
      (value) => tasksOptionsControlReactIds.has(value),
      { ancestorDepth: 5, maxDepth: 6 },
    ))
    || headerControls.find((control) => tasksOptionsControlLabelPattern.test(
      String(control.getAttribute("aria-label") || "").trim(),
    ))
    || null
  );

  const findTasksNewControl = (headerControls, optionsControl) => {
    const candidates = headerControls.filter((control) => (
      control !== optionsControl
      && !control.hasAttribute(tasksImportAttribute)
    ));
    return candidates.find((control) => tasksNewControlLabelPattern.test(
      String(control.getAttribute("aria-label") || "").trim(),
    ))
      || candidates.find((control) => reactInternalGraphIncludes(
        control,
        (value) => tasksNewControlReactIds.has(value),
        { ancestorDepth: 4, maxDepth: 6 },
      ))
      || candidates.find((control) => (
        optionsControl instanceof HTMLElement
        && control.parentElement === optionsControl.parentElement
        && control.getAttribute("aria-haspopup") !== "menu"
      ))
      || null;
  };

  const installTasksImportButton = (root = document) => {
    queryWithin(root, "[data-app-action-sidebar-section]").forEach((section) => {
      if (!(section instanceof HTMLElement) || section.querySelector(`[${tasksImportAttribute}]`)) return;
      const heading = String(
        section.getAttribute("data-app-action-sidebar-section-heading") || "",
      ).trim().toLowerCase();
      const sectionToggle = section.querySelector("[data-app-action-sidebar-section-toggle]");
      const localizedHeading = String(sectionToggle?.textContent || "").trim().toLowerCase();
      if (!taskListSectionHeadings.has(heading) && !taskListSectionHeadings.has(localizedHeading)) return;
      const titleRow = sectionToggle?.parentElement?.parentElement?.parentElement;
      if (!(titleRow instanceof HTMLElement)) return;
      const headerControls = [...titleRow.querySelectorAll("button, [role=button]")]
        .filter((control) => (
          control instanceof HTMLElement
          && control !== sectionToggle
          && !control.hasAttribute(tasksImportAttribute)
        ));
      const optionsControl = findTasksOptionsControl(headerControls);
      const newTaskControl = findTasksNewControl(headerControls, optionsControl);
      if (!(optionsControl instanceof HTMLElement) || !(optionsControl.parentElement instanceof HTMLElement)) return;
      const button = document.createElement("button");
      button.type = "button";
      button.setAttribute(tasksImportAttribute, "true");
      button.setAttribute("aria-label", "导入会话数据");
      inheritNativeButtonClass(button, newTaskControl || optionsControl);
      button.innerHTML = projectImportIcon;
      wrapNativeButtonIcon(button, newTaskControl || optionsControl);
      attachSidebarActionTooltip(button, "导入会话数据");
      ["pointerdown", "mousedown", "mouseup", "touchstart"].forEach((eventName) => {
        button.addEventListener(eventName, stopSidebarActionEvent, true);
      });
      button.addEventListener("click", (event) => {
        stopSidebarActionEvent(event);
        chooseSessionImportFile("", button);
      }, true);
      optionsControl.insertAdjacentElement("beforebegin", button);
      if (typeof window.showDirectoryPicker === "function") {
        const batch = document.createElement("button");
        batch.type = "button";
        batch.setAttribute(batchExportAttribute, "true");
        batch.setAttribute("aria-label", "批量导出会话");
        inheritNativeButtonClass(batch, newTaskControl || optionsControl);
        batch.innerHTML = sessionExportIcon;
        wrapNativeButtonIcon(batch, newTaskControl || optionsControl);
        attachSidebarActionTooltip(batch, "批量导出会话");
        ["pointerdown", "mousedown", "mouseup", "touchstart"].forEach((eventName) => {
          batch.addEventListener(eventName, stopSidebarActionEvent, true);
        });
        batch.addEventListener("click", (event) => {
          stopSidebarActionEvent(event);
          window.__codeySessionToolsInstall?.openBatchExport();
        }, true);
        button.insertAdjacentElement("beforebegin", batch);
      }
    });
  };

  const isLocalProjectPath = (value) => {
    const path = String(value || "").trim();
    return path.startsWith("/") || path.startsWith("\\\\") || /^[A-Za-z]:[\\/]/.test(path);
  };

  const projectPathFromReactValue = (value, projectId, depth = 0, seen = new WeakSet()) => {
    if (!value || (typeof value !== "object" && typeof value !== "function") || depth > 6) return "";
    if (seen.has(value)) return "";
    seen.add(value);
    const valueProjectId = String(value.projectId || value.id || "");
    if (valueProjectId === projectId) {
      const path = [
        value.path,
        value.rootPaths?.[0],
        value.repoPath,
        value.cwd,
      ].find(isLocalProjectPath);
      if (path) return String(path).trim();
    }
    const priorityKeys = ["group", "groups", "actions", "children", "tooltipContent"];
    const keys = [
      ...priorityKeys.filter((key) => Object.prototype.hasOwnProperty.call(value, key)),
      ...Object.keys(value).filter((key) => !priorityKeys.includes(key)),
    ].slice(0, 120);
    for (const key of keys) {
      if (["return", "child", "sibling", "stateNode", "_owner"].includes(key)) continue;
      let path = "";
      try {
        path = projectPathFromReactValue(value[key], projectId, depth + 1, seen);
      } catch {
        continue;
      }
      if (path) return path;
    }
    return "";
  };

  const projectPathFromRow = (project) => {
    const projectId = String(project.getAttribute("data-app-action-sidebar-project-id") || "").trim();
    if (isLocalProjectPath(projectId)) return projectId;
    let fiber = reactFiberFromElement(project);
    for (let depth = 0; fiber && depth < 18; depth += 1, fiber = fiber.return) {
      const path = projectPathFromReactValue(fiber.memoizedProps, projectId)
        || projectPathFromReactValue(fiber.pendingProps, projectId);
      if (path) return path;
    }
    return "";
  };

  const canonicalThreadSessionIdFromReactValue = (
    value,
    depth = 0,
    seen = new WeakSet(),
  ) => {
    if (!value || typeof value !== "object" || depth > 5 || seen.has(value)) return "";
    seen.add(value);
    const direct = normalizeThreadSessionId(value.conversationId);
    if (isCanonicalThreadSessionId(direct)) return direct;
    if (Array.isArray(value)) {
      for (const item of value.slice(0, 32)) {
        const nested = canonicalThreadSessionIdFromReactValue(item, depth + 1, seen);
        if (nested) return nested;
      }
      return "";
    }
    for (const key of ["entry", "tooltipContent", "children", "props"]) {
      const nested = canonicalThreadSessionIdFromReactValue(value[key], depth + 1, seen);
      if (nested) return nested;
    }
    return "";
  };

  const threadSessionIdFromRow = (row) => {
    const rowSessionId = normalizeThreadSessionId(
      row.getAttribute("data-app-action-sidebar-thread-id"),
    );
    if (!rowSessionId.startsWith("client-new-thread:")) return rowSessionId;
    // 新对话的侧栏行可能一直沿用临时 ID，归档操作已使用正式会话 ID。
    const archiveId = normalizeThreadSessionId(row.getAttribute(sidebarArchiveThreadIdAttribute));
    if (isCanonicalThreadSessionId(archiveId)) return archiveId;
    let fiber = reactFiberFromElement(row);
    for (let depth = 0; fiber && depth < 18; depth += 1, fiber = fiber.return) {
      for (const props of [fiber.memoizedProps, fiber.pendingProps]) {
        // 祖先的 children 可能包含其他会话，只读取当前行或其包装组件的直接标识属性。
        const target = depth === 0
          ? props
          : {
            conversationId: props?.conversationId,
            entry: props?.entry,
            tooltipContent: props?.tooltipContent,
          };
        const sessionId = canonicalThreadSessionIdFromReactValue(target);
        if (sessionId) return sessionId;
      }
    }
    return rowSessionId;
  };
  const sessionIdFromActiveThread = (expectedId = "") => {
    const row = visibleSessionElement('[data-app-action-sidebar-thread-active="true"]');
    if (!row) return "";
    if (expectedId && normalizeThreadSessionId(row.getAttribute("data-app-action-sidebar-thread-id")) !== expectedId) return "";
    return threadSessionIdFromRow(row);
  };
  const threadIdentityNode = (row) => (
    row?.hasAttribute?.("data-app-action-sidebar-thread-id")
      ? row
      : row?.querySelector?.("[data-app-action-sidebar-thread-id]")
  );

  const numericThreadTimestamp = (value) => {
    const timestamp = Number(value);
    return Number.isFinite(timestamp) && timestamp > 0 ? timestamp : 0;
  };

  const threadTimestampValueToMs = (value) => {
    const timestamp = numericThreadTimestamp(value);
    if (!timestamp) return 0;
    return timestamp < 1_000_000_000_000 ? timestamp * 1_000 : timestamp;
  };

  const uuidV7ThreadTimestampMs = (sessionId) => {
    const id = normalizeThreadSessionId(sessionId).replaceAll("-", "");
    if (!/^[0-9a-fA-F]{12}/.test(id)) return 0;
    const timestamp = Number.parseInt(id.slice(0, 12), 16);
    return Number.isFinite(timestamp) && timestamp > 0 ? timestamp : 0;
  };

  const threadTimestampMsFromPayload = (payload) => (
    numericThreadTimestamp(payload?.recency_at_ms ?? payload?.recencyAtMs)
    || threadTimestampValueToMs(payload?.recency_at ?? payload?.recencyAt)
    || numericThreadTimestamp(payload?.updated_at_ms ?? payload?.updatedAtMs)
    || threadTimestampValueToMs(payload?.updated_at ?? payload?.updatedAt)
    || numericThreadTimestamp(payload?.created_at_ms ?? payload?.createdAtMs)
    || threadTimestampValueToMs(payload?.created_at ?? payload?.createdAt)
    || uuidV7ThreadTimestampMs(
      payload?.id ?? payload?.thread_id ?? payload?.threadId
      ?? payload?.conversation_id ?? payload?.conversationId
      ?? payload?.session_id ?? payload?.sessionId,
    )
  );

  const formatRelativeThreadTime = (timestampMs, nowMs = Date.now()) => {
    const timestamp = numericThreadTimestamp(timestampMs);
    if (!timestamp) return "";
    const elapsedSeconds = Math.max(0, Math.floor((nowMs - timestamp) / 1_000));
    if (elapsedSeconds < 60) return "刚刚";
    const minutes = Math.floor(elapsedSeconds / 60);
    if (minutes < 60) return `${minutes} 分`;
    const hours = Math.floor(minutes / 60);
    if (hours < 24) return `${hours} 小时`;
    const days = Math.floor(hours / 24);
    if (days < 7) return `${days} 天`;
    const weeks = Math.floor(days / 7);
    if (weeks < 5) return `${weeks} 周`;
    const months = Math.floor(days / 30);
    if (days < 365) return `${Math.max(1, months)} 月`;
    return `${Math.max(1, Math.floor(days / 365))} 年`;
  };

  const threadUpdatedAtPlacement = (row, label) => {
    const contentRoot = [...(row.children || [])].find((child) => (
      String(child.className || "").includes("h-full w-full items-center")
    ));
    if (contentRoot) {
      let mount = contentRoot;
      let children = [...(mount.children || [])].filter((child) => child !== label);
      let mainContentIndex = children.findIndex((child) => {
        const className = String(child.className || "");
        return className.includes("min-w-0") && className.includes("flex-1");
      });
      let trailing = mainContentIndex >= 0 ? children.slice(mainContentIndex + 1) : [];
      if (mainContentIndex >= 0 && trailing.length === 0) {
        const indentWrapper = children[mainContentIndex];
        const innerChildren = [...(indentWrapper?.children || [])].filter((child) => child !== label);
        const innerMainIndex = innerChildren.findIndex((child) => {
          const className = String(child.className || "");
          return className.includes("min-w-0") && className.includes("flex-1");
        });
        if (innerMainIndex >= 0) {
          mount = indentWrapper;
          children = innerChildren;
          mainContentIndex = innerMainIndex;
          trailing = innerChildren.slice(innerMainIndex + 1);
        }
      }
      return {
        before: mainContentIndex >= 0 ? children[mainContentIndex + 1] || null : null,
        mount,
        statusRail: trailing[0] || null,
        trailing,
      };
    }
    const titleNode = row.querySelector?.(
      "[data-thread-title], [data-app-action-sidebar-thread-title], .truncate.select-none, .truncate.text-base",
    );
    return { before: null, mount: titleNode?.parentElement || row, statusRail: null, trailing: [] };
  };

  const hasNativeThreadStatus = (row, label) => {
    if (nativeReactThreadStatusVisible(row)) return true;
    const { trailing } = threadUpdatedAtPlacement(row, label);
    const candidates = (trailing || []).filter((child) => (
      child instanceof HTMLElement
      && child !== label
      && !child.hasAttribute?.(threadUpdatedAtAttribute)
    ));
    for (const candidate of candidates) {
      if (nativeElementLooksLikeThreadStatus(candidate)) return true;
    }
    return false;
  };

  const nativeReactThreadStatusState = (row) => {
    if (!(row instanceof HTMLElement)) return null;
    // Codex owns the canonical loading/unread flags even when its status icon
    // is moved or updated without adding a new element to the trailing rail.
    const fiberKey = Object.keys(row).find((key) => key.startsWith("__reactFiber$"));
    let fiber = fiberKey ? row[fiberKey] : null;
    for (let depth = 0; fiber && depth < 12; depth += 1, fiber = fiber.return) {
      const statusState = fiber.memoizedProps?.statusState || fiber.pendingProps?.statusState;
      if (!statusState || typeof statusState !== "object") continue;
      return statusState;
    }
    return null;
  };

  const nativeThreadStatusTypeLooksActive = (value) => (
    /^(?:loading|processing|running|working|streaming|generating|in(?:[_ -]?progress))$/i
      .test(String(value || "").trim())
  );

  const nativeReactThreadStatusVisible = (row) => {
    const statusState = nativeReactThreadStatusState(row);
    if (!statusState) return false;
    return statusState.unread === true || nativeThreadStatusTypeLooksActive(statusState.type);
  };

  const nativeThreadStatusClassPattern = /\b(?:animate-|spinner)\b/i;

  const nativeElementLooksLikeThreadStatus = (element) => {
    if (!(element instanceof HTMLElement)) return false;
    if (element.matches?.("button, [role=button], [role=menuitem]")) return false;
    const statusText = [
      element.textContent || "",
      element.getAttribute?.("aria-label") || "",
      element.getAttribute?.("role") || "",
      element.getAttribute?.("title") || "",
      element.title || "",
    ].join(" ");
    // A completed marker can remain on the active row until another thread is
    // selected. Only active work should temporarily displace the timestamp.
    if (/(running|processing|working|loading|streaming|generating|in progress|运行中|进行中|处理中|加载中|生成中)/i.test(statusText)) return true;
    const className = String(element.className || "");
    if (nativeThreadStatusClassPattern.test(className)) return true;
    return [...(element.children || [])].some((child) => nativeElementLooksLikeThreadStatus(child));
  };

  const nativeThreadWorkState = (row) => {
    const statusState = nativeReactThreadStatusState(row);
    const completed = /^(?:complete(?:d)?|finished|done|error|failed|failure|interrupted|cancelled|canceled|stopped)$/i
      .test(String(statusState?.type || "").trim());
    const { trailing } = threadUpdatedAtPlacement(row);
    return {
      completed,
      workInProgress: !completed && (
        nativeThreadStatusTypeLooksActive(statusState?.type)
        || (trailing || []).some((candidate) => nativeElementLooksLikeThreadStatus(candidate))
      ),
    };
  };

  const threadKindFromRow = (row) => {
    const identity = threadIdentityNode(row);
    return String(
      identity?.getAttribute?.("data-app-action-sidebar-thread-kind")
      || row?.getAttribute?.("data-app-action-sidebar-thread-kind")
      || "",
    ).trim();
  };

  const threadHostIdFromRow = (row) => {
    if (threadKindFromRow(row) === "remote") return "remote";
    const identity = threadIdentityNode(row);
    return String(
      identity?.getAttribute?.("data-app-action-sidebar-thread-host-id")
      || row?.getAttribute?.("data-app-action-sidebar-thread-host-id")
      || "local",
    ).trim() || "local";
  };

  const remoteThreadTaskFromRow = (row, sessionId) => {
    const identity = threadIdentityNode(row) || row;
    if (!(identity instanceof HTMLElement)) return null;
    const expectedTaskId = normalizeThreadSessionId(sessionId).replace(/^remote:/, "");
    let fiber = reactFiberFromElement(identity);
    for (let depth = 0; fiber && depth < 18; depth += 1, fiber = fiber.return) {
      for (const props of [fiber.memoizedProps, fiber.pendingProps]) {
        const task = props?.task ?? props?.entry?.task;
        if (!task || typeof task !== "object") continue;
        const taskId = String(task.id || "").trim();
        if (!expectedTaskId || !taskId || taskId === expectedTaskId) return task;
      }
    }
    return null;
  };

  const threadTimestampCacheKey = (hostId, sessionId) => (
    `${String(hostId || "local").trim() || "local"}\u0000${normalizeThreadSessionId(sessionId)}`
  );

  const threadProjectListIdFromRow = (row) => String(
    row?.closest?.(sidebarProjectListSelector)
      ?.getAttribute?.("data-app-action-sidebar-project-list-id")
    || "",
  ).trim();

  const cancelThreadRunningRecheck = (cacheKey) => {
    if (!threadRunningRecheckTimers.has(cacheKey)) return;
    window.clearTimeout(threadRunningRecheckTimers.get(cacheKey));
    threadRunningRecheckTimers.delete(cacheKey);
  };

  const threadObservationMatchesRow = (row, observation, cacheKey) => (
    observation?.cacheKey === cacheKey
    && observation.hostId === threadHostIdFromRow(row)
    && observation.sessionId === threadSessionIdFromRow(threadIdentityNode(row) || row)
  );

  const syncThreadRunningRows = (cacheKey, workInProgress) => {
    forEachTrackedThreadRow((row) => {
      const observation = threadWorkStateByRow.get(row);
      if (!threadObservationMatchesRow(row, observation, cacheKey)) return;
      // 其他列表未更新的运行图标仍属于上一轮，需先观测到非运行状态，
      // 该行后续的运行信号才可启动新一轮。
      if (!workInProgress && observation.detectedWorkInProgress) observation.suppressed = true;
      updateThreadRunningPriority(row, workInProgress);
    });
  };

  const finishThreadRunningState = (cacheKey, state) => {
    state.workInProgress = false;
    state.missingSince = null;
    state.completionVersion = (state.completionVersion || 0) + 1;
    rememberBoundedMapValue(threadRunningStateByCacheKey, cacheKey, state);
    cancelThreadRunningRecheck(cacheKey);
    syncThreadRunningRows(cacheKey, false);
    return false;
  };

  const hasObservedThreadWorkInProgress = (cacheKey) => {
    let running = false;
    forEachTrackedThreadRow((row) => {
      const observation = threadWorkStateByRow.get(row);
      if (observation?.detectedWorkInProgress && !observation.suppressed
        && threadObservationMatchesRow(row, observation, cacheKey)) running = true;
    });
    return running;
  };

  const scheduleThreadRunningRecheck = (cacheKey, delayMs) => {
    if (disposed || !cacheKey || threadRunningRecheckTimers.has(cacheKey)) return;
    const timer = window.setTimeout(() => {
      threadRunningRecheckTimers.delete(cacheKey);
      if (disposed) return;
      const state = threadRunningStateByCacheKey.get(cacheKey);
      if (!state || !Number.isFinite(state.missingSince)) return;
      const remainingMs = threadRunningLossGraceMs - (Date.now() - state.missingSince);
      if (remainingMs > 0) {
        scheduleThreadRunningRecheck(cacheKey, remainingMs);
        return;
      }
      refreshTrackedThreadUpdatedTimes();
      const current = threadRunningStateByCacheKey.get(cacheKey);
      if (current?.workInProgress && Number.isFinite(current.missingSince)
        && Date.now() - current.missingSince >= threadRunningLossGraceMs) {
        finishThreadRunningState(cacheKey, current);
      }
    }, Math.max(0, Number(delayMs) || 0));
    threadRunningRecheckTimers.set(cacheKey, timer);
  };

  const stableThreadWorkInProgress = (
    cacheKey,
    detectedWorkInProgress,
    completed = false,
    runningContext = {},
    now = Date.now(),
  ) => {
    if (!cacheKey) return detectedWorkInProgress;
    const state = threadRunningStateByCacheKey.get(cacheKey);
    if (completed) return finishThreadRunningState(cacheKey, { ...state, ...runningContext });
    if (detectedWorkInProgress) {
      rememberBoundedMapValue(
        threadRunningStateByCacheKey,
        cacheKey,
        {
          ...(threadRunningStateByCacheKey.get(cacheKey) || {}),
          ...runningContext,
          missingSince: null,
          workInProgress: true,
        },
      );
      cancelThreadRunningRecheck(cacheKey);
      return true;
    }
    if (!state?.workInProgress) return false;
    if (runningContext.sessionId) state.sessionId = runningContext.sessionId;
    if (runningContext.hostId) state.hostId = runningContext.hostId;
    if (runningContext.projectListId) state.projectListId = runningContext.projectListId;
    if (hasObservedThreadWorkInProgress(cacheKey)) {
      state.missingSince = null;
      cancelThreadRunningRecheck(cacheKey);
      return true;
    }
    if (!Number.isFinite(state.missingSince)) {
      state.missingSince = now;
      rememberBoundedMapValue(threadRunningStateByCacheKey, cacheKey, state);
    }
    const remainingMs = threadRunningLossGraceMs - (now - state.missingSince);
    if (remainingMs > 0) {
      scheduleThreadRunningRecheck(cacheKey, remainingMs);
      return true;
    }
    return finishThreadRunningState(cacheKey, state);
  };

  const sidebarThreadTimestampState = (row, now = Date.now()) => {
    const nativeState = nativeThreadWorkState(row);
    const detectedWorkInProgress = nativeState.workInProgress;
    const identity = threadIdentityNode(row);
    if (!(identity instanceof HTMLElement)) {
      return {
        cacheKey: "",
        completedWork: false,
        hostId: "local",
        sessionId: "",
        workInProgress: detectedWorkInProgress,
      };
    }
    const sessionId = normalizeThreadSessionId(threadSessionIdFromRow(identity));
    const hostId = threadHostIdFromRow(row);
    const kind = threadKindFromRow(row);
    if (!sessionId) {
      return {
        cacheKey: "",
        completedWork: false,
        hostId,
        kind,
        sessionId: "",
        workInProgress: detectedWorkInProgress,
      };
    }
    const cacheKey = threadTimestampCacheKey(hostId, sessionId);
    const previous = threadWorkStateByRow.get(row);
    // 仅在临时会话获得正式 ID 时迁移状态；复用行或切换主机不能迁移其他
    // 会话的运行状态，也不能取消其复查定时器。
    if (previous?.cacheKey !== cacheKey && previous?.hostId === hostId
      && previous?.sessionId?.startsWith("client-new-thread:")
      && !sessionId.startsWith("client-new-thread:")) {
      const previousRunningState = threadRunningStateByCacheKey.get(previous.cacheKey);
      if (previousRunningState && !threadRunningStateByCacheKey.has(cacheKey)) {
        rememberBoundedMapValue(
          threadRunningStateByCacheKey,
          cacheKey,
          { ...previousRunningState, hostId, sessionId },
        );
      }
      threadRunningStateByCacheKey.delete(previous.cacheKey);
      cancelThreadRunningRecheck(previous.cacheKey);
    }
    const shared = threadRunningStateByCacheKey.get(cacheKey);
    const sameIdentity = previous?.cacheKey === cacheKey;
    const observation = {
      cacheKey,
      completionVersion: shared?.completionVersion || 0,
      detectedWorkInProgress,
      hostId,
      nativeCompleted: nativeState.completed,
      sessionId,
      suppressed: detectedWorkInProgress && sameIdentity && (
        previous.suppressed === true
        || (previous.detectedWorkInProgress && (
          shared?.workInProgress === false
          || (previous.completionVersion || 0) < (shared?.completionVersion || 0)
        ))
      ),
    };
    threadWorkStateByRow.set(row, observation);
    const previouslyRunning = shared?.workInProgress === true;
    const workInProgress = stableThreadWorkInProgress(
      cacheKey,
      detectedWorkInProgress && !observation.suppressed,
      nativeState.completed && (!sameIdentity || !previous.nativeCompleted),
      {
        hostId,
        projectListId: threadProjectListIdFromRow(row),
        sessionId,
      },
      now,
    );
    const completedWork = previouslyRunning && !workInProgress;
    if (!previouslyRunning && workInProgress) syncThreadRunningRows(cacheKey, true);
    return {
      cacheKey,
      completedWork,
      hostId,
      kind,
      sessionId,
      workInProgress,
    };
  };

  const syncRemoteThreadUpdatedAt = (row, state) => {
    if (state.kind !== "remote") return false;
    pendingThreadUpdatedAtRefs.delete(state.cacheKey);
    threadUpdatedAtRequestedAt.delete(state.cacheKey);
    const task = remoteThreadTaskFromRow(row, state.sessionId);
    if (!task) return true;
    const timestamp = threadTimestampMsFromPayload(task);
    if (!timestamp) {
      threadUpdatedAtCache.delete(state.cacheKey);
    } else {
      rememberBoundedMapValue(threadUpdatedAtCache, state.cacheKey, timestamp);
    }
    updateThreadUpdatedAt(row, timestamp);
    return true;
  };

  const sidebarThreadListItem = (row) => {
    let current = threadIdentityNode(row) || row;
    while (current instanceof HTMLElement) {
      if (
        current.getAttribute?.("role") === "listitem"
        && !current.querySelector?.("[data-app-action-sidebar-project-row]")
      ) return current;
      const parent = current.parentElement;
      if (!(parent instanceof HTMLElement)) break;
      if (
        parent.getAttribute?.("role") === "list"
        || parent.hasAttribute?.("data-app-action-sidebar-project-list-id")
      ) return current;
      current = parent;
    }
    return row instanceof HTMLElement ? row : null;
  };

  const updateThreadRunningPriority = (row, workInProgress) => {
    const item = sidebarThreadListItem(row);
    if (!(item instanceof HTMLElement)) return;
    if (workInProgress) {
      if (item.getAttribute(threadRunningAttribute) !== "true") {
        item.setAttribute(threadRunningAttribute, "true");
      }
    } else if (item.hasAttribute(threadRunningAttribute)) {
      item.removeAttribute(threadRunningAttribute);
    }
  };

  const projectThreadSessionIdsFromReact = (projectList) => {
    const sessionIds = new Set();
    if (!(projectList instanceof HTMLElement)) return sessionIds;
    let fiber = reactFiberFromElement(projectList);
    for (let depth = 0; fiber && depth < 8; depth += 1, fiber = fiber.return) {
      for (const props of [fiber.memoizedProps, fiber.pendingProps]) {
        const threadKeys = Array.isArray(props?.threadKeys)
          ? props.threadKeys
          : props?.group?.threadKeys;
        if (!Array.isArray(threadKeys)) continue;
        threadKeys.slice(0, maxSessionCacheEntries).forEach((threadKey) => {
          const sessionId = normalizeThreadSessionId(
            typeof threadKey === "string"
              ? threadKey
              : threadKey?.sessionId ?? threadKey?.threadId ?? threadKey?.id,
          );
          if (sessionId) sessionIds.add(sessionId);
        });
        return sessionIds;
      }
    }
    return sessionIds;
  };

  const visibleProjectThreadSessionIds = (projectList) => new Set(
    queryWithin(projectList, sidebarThreadRowSelector)
      .map((row) => threadIdentityNode(row) || row)
      .filter((row) => row instanceof HTMLElement)
      .map((row) => normalizeThreadSessionId(threadSessionIdFromRow(row)))
      .filter(Boolean),
  );

  const projectListIsExpanded = (projectList) => {
    const projectItem = projectList.closest?.('[role="listitem"]');
    if (!(projectItem instanceof HTMLElement)) return true;
    const toggle = queryWithin(projectItem, "button, [role=button]").find((button) => (
      !button.closest?.(sidebarProjectListSelector)
      && button.getAttribute?.("aria-expanded") != null
    ));
    return !toggle || toggle.getAttribute("aria-expanded") === "true";
  };

  const projectShowAllButtonText = (button) => String(
    button?.textContent
    || button?.innerText
    || button?.getAttribute?.("aria-label")
    || button?.getAttribute?.("title")
    || "",
  ).replace(/\s+/g, " ").trim();

  const projectShowAllLabelPattern = /^(?:展开显示|继续展开|显示更多|查看更多|加载更多|全部显示|显示全部|顯示更多|展開顯示|繼續展開|載入更多|全部顯示|顯示全部|Show more|Load more|Show all)$/i;

  const isUsableProjectShowAllCandidate = (button) => (
    button instanceof HTMLElement
    && !button.disabled
    && button.getAttribute?.("aria-disabled") !== "true"
    && button.getAttribute?.("aria-expanded") !== "true"
    && !button.closest?.(sidebarThreadRowSelector)
  );

  const projectShowAllButton = (projectList) => {
    const candidates = queryWithin(
      projectList,
      "button, [role=button]",
    ).filter(isUsableProjectShowAllCandidate);

    const fiberMatch = candidates.find((button) => reactInternalGraphIncludes(
      button,
      (value) => value === "sidebarElectron.showMore",
      { ancestorDepth: 3, maxDepth: 6 },
    ));
    if (fiberMatch) return fiberMatch;

    return candidates.find((button) => (
      projectShowAllLabelPattern.test(projectShowAllButtonText(button))
    )) || null;
  };

  const projectListsForRunningRecovery = (root) => {
    const directLists = queryWithin(root, sidebarProjectListSelector);
    if (directLists.length || !(root instanceof HTMLElement)) return directLists;
    const projectItem = root.closest?.('[role="listitem"]');
    return projectItem instanceof HTMLElement
      ? queryWithin(projectItem, sidebarProjectListSelector)
      : directLists;
  };

  const recoverHiddenRunningThreads = (root = document) => {
    if (!threadRunningStateByCacheKey.size) return;
    const runningStates = [...threadRunningStateByCacheKey.values()]
      .filter((state) => state?.sessionId && state.workInProgress);
    if (!runningStates.length) return;
    const now = Date.now();
    projectListsForRunningRecovery(root).forEach((projectList) => {
      if (!(projectList instanceof HTMLElement)) return;
      if (projectList.getAttribute(sidebarProjectShowAllAttribute) === "true") return;
      if (!projectListIsExpanded(projectList)) return;
      const projectListId = String(
        projectList.getAttribute("data-app-action-sidebar-project-list-id") || "",
      ).trim();
      const allSessionIds = projectThreadSessionIdsFromReact(projectList);
      const visibleSessionIds = visibleProjectThreadSessionIds(projectList);
      const hasHiddenRunningThread = runningStates.some((state) => {
        const sessionId = normalizeThreadSessionId(state.sessionId);
        if (!sessionId || visibleSessionIds.has(sessionId)) return false;
        if (allSessionIds.has(sessionId)) return true;
        return !allSessionIds.size
          && Boolean(projectListId)
          && state.projectListId === projectListId;
      });
      if (!hasHiddenRunningThread) return;
      const lastClickedAt = projectRunningRecoveryClickedAt.get(projectList) || 0;
      if (now - lastClickedAt < projectRunningRecoveryClickCooldownMs) return;
      const button = projectShowAllButton(projectList);
      if (!(button instanceof HTMLElement) || typeof button.click !== "function") return;
      projectRunningRecoveryClickedAt.set(projectList, now);
      try {
        button.click();
      } catch {
        projectRunningRecoveryClickedAt.delete(projectList);
      }
    });
  };

  const placeThreadUpdatedAt = (row, label) => {
    const { before, mount } = threadUpdatedAtPlacement(row, label);
    if (!(mount instanceof HTMLElement)) return;
    const children = [...(mount.children || [])];
    const labelIndex = children.indexOf(label);
    if (before instanceof HTMLElement) {
      const beforeIndex = children.indexOf(before);
      if (label.parentElement !== mount || labelIndex !== beforeIndex - 1) {
        mount.insertBefore(label, before);
      }
    } else if (label.parentElement !== mount || labelIndex !== children.length - 1) {
      mount.appendChild(label);
    }
  };

  const updateThreadUpdatedAt = (row, timestampMs) => {
    if (!(row instanceof HTMLElement)) return;
    const timestamp = numericThreadTimestamp(timestampMs);
    const labels = [...(row.querySelectorAll?.(`[${threadUpdatedAtAttribute}]`) || [])];
    let label = labels.shift() || null;
    labels.forEach((duplicate) => duplicate.remove());
    if (!timestamp) {
      label?.remove();
      return;
    }
    if (hasNativeThreadStatus(row, label)) {
      label?.remove();
      return;
    }
    if (!(label instanceof HTMLElement)) {
      label = document.createElement("time");
      label.setAttribute(threadUpdatedAtAttribute, "true");
    }
    // Codex reserves the native status/action rail with trailing siblings and
    // absolutely positioned icons. Keep the time immediately after the flexible
    // title region so it stays before that rail instead of covering its icons.
    placeThreadUpdatedAt(row, label);
    const relative = formatRelativeThreadTime(timestamp);
    const timestampText = String(timestamp);
    if (
      label.getAttribute(threadUpdatedAtMsAttribute) === timestampText
      && label.textContent === relative
    ) return;
    const date = new Date(timestamp);
    const fullTime = Number.isNaN(date.getTime()) ? "" : date.toLocaleString();
    const datetime = Number.isNaN(date.getTime()) ? "" : date.toISOString();
    const ariaLabel = `最后消息：${relative}${fullTime ? `（${fullTime}）` : ""}`;
    const title = fullTime ? `最后消息：${fullTime}` : "最后消息时间";
    label.setAttribute(threadUpdatedAtMsAttribute, timestampText);
    label.setAttribute("datetime", datetime);
    label.setAttribute("aria-label", ariaLabel);
    label.title = title;
    label.textContent = relative;
  };

  const renderCachedThreadUpdatedAt = (row) => {
    const identity = threadIdentityNode(row);
    if (!(identity instanceof HTMLElement)) return "";
    const sessionId = normalizeThreadSessionId(threadSessionIdFromRow(identity));
    if (!sessionId) return "";
    threadUpdatedAtRows.add(row);
    const timestamp = threadUpdatedAtCache.get(
      threadTimestampCacheKey(threadHostIdFromRow(row), sessionId),
    );
    updateThreadUpdatedAt(row, timestamp || 0);
    return sessionId;
  };

  const forEachTrackedThreadRow = (callback) => {
    threadUpdatedAtRows.forEach((row) => {
      if (!(row instanceof HTMLElement) || row.isConnected === false) {
        threadUpdatedAtRows.delete(row);
        return;
      }
      callback(row);
    });
  };

  const flushThreadUpdatedAtFetch = async () => {
    if (disposed || threadUpdatedAtFetchInFlight || !pendingThreadUpdatedAtRefs.size) return;
    const refs = [...pendingThreadUpdatedAtRefs.values()].slice(0, maxPendingThreadTimestampRefs);
    refs.forEach(({ cacheKey }) => pendingThreadUpdatedAtRefs.delete(cacheKey));
    threadUpdatedAtFetchInFlight = true;
    try {
      const sessionIds = [...new Set(refs.map(({ sessionId }) => sessionId))];
      const result = await callBridge(
        threadTimestampBridgePath,
        { sessionIds },
        { timeoutMs: threadTimestampFetchTimeoutMs },
      );
      if (disposed) return;
      if (result?.status !== "ok" || !result.timestamps || typeof result.timestamps !== "object") {
        throw new Error(result?.message || "Codey thread timestamp bridge is unavailable");
      }
      const refreshedCacheKeys = new Set();
      refs.forEach((ref) => {
        const timestamp = threadTimestampValueToMs(result.timestamps[ref.sessionId]);
        if (!timestamp) {
          threadUpdatedAtCache.delete(ref.cacheKey);
        } else {
          rememberBoundedMapValue(threadUpdatedAtCache, ref.cacheKey, timestamp);
        }
        rememberBoundedMapValue(threadUpdatedAtRequestedAt, ref.cacheKey, Date.now());
        refreshedCacheKeys.add(ref.cacheKey);
      });
      forEachTrackedThreadRow((row) => {
        const identity = threadIdentityNode(row);
        const sessionId = identity instanceof HTMLElement
          ? normalizeThreadSessionId(threadSessionIdFromRow(identity))
          : "";
        const cacheKey = threadTimestampCacheKey(threadHostIdFromRow(row), sessionId);
        if (refreshedCacheKeys.has(cacheKey)) renderCachedThreadUpdatedAt(row);
      });
    } catch {
      // A failed read keeps the previous label and waits for the ordinary
      // one-minute refresh. Never retry in a tight loop on the renderer thread.
      if (disposed) return;
      refs.forEach(({ cacheKey }) => {
        rememberBoundedMapValue(threadUpdatedAtRequestedAt, cacheKey, Date.now());
      });
    } finally {
      threadUpdatedAtFetchInFlight = false;
      if (!disposed && pendingThreadUpdatedAtRefs.size) {
        threadUpdatedAtFetchTimer = window.setTimeout(() => {
          threadUpdatedAtFetchTimer = 0;
          void flushThreadUpdatedAtFetch();
        }, 40);
      }
    }
  };

  const scheduleThreadUpdatedAtFetch = () => {
    if (disposed || threadUpdatedAtFetchTimer || threadUpdatedAtFetchInFlight || !pendingThreadUpdatedAtRefs.size) return;
    threadUpdatedAtFetchTimer = window.setTimeout(() => {
      threadUpdatedAtFetchTimer = 0;
      void flushThreadUpdatedAtFetch();
    }, 40);
  };

  const refreshThreadUpdatedAtRow = (row, now, forceRefresh = false) => {
    if (!(row instanceof HTMLElement)) return;
    const {
      cacheKey,
      completedWork,
      hostId,
      kind,
      sessionId,
      workInProgress,
    } = sidebarThreadTimestampState(row, now);
    updateThreadRunningPriority(row, workInProgress);
    renderCachedThreadUpdatedAt(row);
    if (!sessionId || sessionId.startsWith("client-new-thread:")) return;
    if (syncRemoteThreadUpdatedAt(row, {
      cacheKey,
      hostId,
      kind,
      sessionId,
    })) return;
    if (completedWork) threadUpdatedAtRequestedAt.delete(cacheKey);
    if (
      !forceRefresh
      && now - (threadUpdatedAtRequestedAt.get(cacheKey) || 0)
        < threadTimestampRefreshIntervalMs
    ) return;
    pendingThreadUpdatedAtRefs.set(cacheKey, {
      cacheKey,
      hostId,
      sessionId,
    });
    rememberBoundedMapValue(threadUpdatedAtRequestedAt, cacheKey, now);
  };

  const installThreadUpdatedTimes = (root = document, forceRefresh = false) => {
    const now = Date.now();
    // Virtualized sidebar rows can be replaced without another metadata
    // response. Release detached rows whenever an incremental/full scan runs.
    forEachTrackedThreadRow(() => {});
    queryWithin(root, "[data-app-action-sidebar-thread-row]").forEach((row) => {
      refreshThreadUpdatedAtRow(row, now, forceRefresh);
    });
    scheduleThreadUpdatedAtFetch();
  };

  const refreshTrackedThreadUpdatedTimes = (forceRefresh = false) => {
    if (disposed) return;
    const now = Date.now();
    // The mutation observer and deferred initial scan register visible rows.
    // Periodic and focus/page recovery only revisit those tracked rows, keeping
    // full-document work away from interaction-sensitive renderer events.
    forEachTrackedThreadRow((row) => {
      refreshThreadUpdatedAtRow(row, now, forceRefresh);
    });
    scheduleThreadUpdatedAtFetch();
  };

  const inspectAppServerScopeValue = (value) => {
    let descriptors;
    try {
      descriptors = Object.getOwnPropertyDescriptors(value);
    } catch {
      return null;
    }
    const hasFunction = (name) => {
      if (typeof descriptors[name]?.value === "function") return true;
      try {
        return typeof value[name] === "function";
      } catch {
        return false;
      }
    };
    return {
      candidate: hasFunction("get")
        && hasFunction("set")
        && hasFunction("watch")
        && hasFunction("when")
        && Object.prototype.hasOwnProperty.call(descriptors, "query"),
      descriptors,
      children: null,
    };
  };

  const appServerScopeChildren = (inspection) => {
    if (inspection.children) return inspection.children;
    const children = [];
    for (const [key, descriptor] of Object.entries(inspection.descriptors)) {
      if (
        !Object.prototype.hasOwnProperty.call(descriptor, "value")
        || ["return", "child", "sibling", "alternate", "stateNode", "_owner"].includes(key)
      ) continue;
      const nested = descriptor.value;
      if (nested && (typeof nested === "object" || typeof nested === "function")) children.push(nested);
    }
    inspection.children = children;
    inspection.descriptors = null;
    return children;
  };

  // `inspections` memoizes per-object results for one synchronous scan. Fibers
  // share large objects (one has ~35k own keys), and re-enumerating them for
  // every fiber blocked the main thread for ~2 s per failed discovery.
  const collectAppServerScopeCandidates = (root, candidates, seen, inspections) => {
    const queue = [{ depth: 0, value: root }];
    let cursor = 0;
    let inspected = 0;
    while (cursor < queue.length && inspected < 600 && candidates.length < 48) {
      const { depth, value } = queue[cursor];
      cursor += 1;
      if (
        !value
        || (typeof value !== "object" && typeof value !== "function")
        || seen.has(value)
      ) continue;
      seen.add(value);
      inspected += 1;
      let inspection = inspections.get(value);
      if (inspection === undefined) {
        inspection = inspectAppServerScopeValue(value);
        inspections.set(value, inspection);
      }
      if (!inspection) continue;
      if (inspection.candidate) candidates.push(value);
      if (depth >= 6) continue;
      for (const nested of appServerScopeChildren(inspection)) {
        queue.push({ depth: depth + 1, value: nested });
      }
    }
  };

  const appServerManagerFromReact = (resolver) => {
    const elements = [...new Set([
      ...Array.from(document.querySelectorAll("[data-app-action-sidebar-thread-row]") || []),
      ...Array.from(document.querySelectorAll("[data-turn-key]") || []),
      document.querySelector("[data-app-action-sidebar-section]"),
      document.querySelector("[data-app-action-sidebar-project-row]"),
      document.querySelector("#root"),
      document.body,
    ].filter((element) => element instanceof HTMLElement))].slice(0, 32);
    const seenScopes = new WeakSet();
    const inspections = new WeakMap();
    for (const element of elements) {
      let fiber = reactFiberFromElement(element);
      for (let depth = 0; fiber && depth < 24; depth += 1, fiber = fiber.return) {
        const candidates = [];
        const seenValues = new WeakSet();
        collectAppServerScopeCandidates(fiber.memoizedState, candidates, seenValues, inspections);
        collectAppServerScopeCandidates(fiber.memoizedProps, candidates, seenValues, inspections);
        collectAppServerScopeCandidates(fiber.dependencies, candidates, seenValues, inspections);
        collectAppServerScopeCandidates(fiber.updateQueue, candidates, seenValues, inspections);
        for (const scope of candidates) {
          if (seenScopes.has(scope)) continue;
          seenScopes.add(scope);
          try {
            const manager = resolver(scope, "local");
            if (
              manager
              && ["sendRequest", "refreshRecentConversations", "codeyReconcileCompletedConversation"]
                .some((method) => typeof manager[method] === "function")
            ) return manager;
          } catch {
            continue;
          }
        }
      }
    }
    return null;
  };
  window.__codeyAppServerManagerFromReact = appServerManagerFromReact;

  const declaredMethod = (object, name) => {
    for (let depth = 0; object && depth < 8; depth += 1) {
      const descriptor = Object.getOwnPropertyDescriptor(object, name);
      if (descriptor) return typeof descriptor.value === "function" ? descriptor.value : null;
      object = Object.getPrototypeOf(object);
    }
    return null;
  };

  // AppServerManager 运行在桌面宿主进程，页面只在宿主连接信号里持有它的 RPC
  // 存根：{status:"ready", client:{hostId, rpc}}。存根的任意属性都可调用，
  // 只能按原型上的 dup/onRpcBroken 识别。
  const isAppServerRpcStub = (value) => (
    typeof value === "function"
    && Boolean(declaredMethod(value, "dup"))
    && Boolean(declaredMethod(value, "onRpcBroken"))
  );
  const hostedAppServerConnection = (state, hostId) => (
    state?.status === "ready"
    && state.client?.hostId === hostId
    && isAppServerRpcStub(state.client.rpc)
  );

  // RPC 结果用完即释放，与 Codex 自己调用宿主接口的方式一致。
  const callHostedAppServer = async (call) => {
    const pending = call();
    try {
      return await pending;
    } finally {
      try { pending?.[Symbol.dispose]?.(); } catch {}
    }
  };

  // 原生 app-server 两次确认已结束、其间没有新提交，才退订并按重连恢复的方式
  // 重新载入；尚未确认的提交没有轮次 ID，不会被当作卡住。
  const reconcileHostedConversation = async (rpc, params) => {
    const conversationId = params?.conversationId;
    if (conversationId == null) return false;
    const runningTurnId = async () => {
      const state = await callHostedAppServer(() => rpc().getThreadExecutionState(conversationId));
      return state?.inProgress === true && state.activeTurnId != null
        ? state.activeTurnId : null;
    };
    const readStatus = async () => {
      const response = await callHostedAppServer(() => rpc().sendRequest("thread/read", {
        threadId: conversationId,
        includeTurns: false,
      }));
      const status = response?.thread?.status;
      return typeof status === "string" ? status : status?.type;
    };
    const turnId = await runningTurnId();
    if (turnId == null) return false;
    const status = await readStatus();
    if (status !== "idle" && status !== "systemError" && status !== "error") return false;
    await new Promise((resolve) => window.setTimeout(resolve, 250));
    if (await readStatus() !== status || await runningTurnId() !== turnId) return false;
    const cwd = await callHostedAppServer(() => rpc().getConversationCwd(conversationId));
    // 宿主只在本窗口持有该会话的历史流时退订，退订后标记 needs_resume 并释放流。
    await callHostedAppServer(() => rpc().unsubscribeInactiveConversation(conversationId));
    if (await runningTurnId() === turnId) return false;
    await callHostedAppServer(() => rpc().resumeConversation({
      ...params,
      workspaceRoots: params.workspaceRoots?.length ? params.workspaceRoots : cwd ? [cwd] : ["/"],
    }));
    const state = await callHostedAppServer(() => rpc().getThreadExecutionState(conversationId));
    return state != null && state.inProgress !== true;
  };

  // 宿主托管时页面拿不到会话状态：删除前由宿主退订并标记待恢复，再按原流程直接
  // 退订一次；app-server 仍可能保留已加载的会话，后端为此记录删除墓碑并在启动
  // 维护时重放。完成后经宿主恢复重建页面历史。
  const prepareHostedMessageDeletion = async (rpc, conversationId) => {
    const state = await callHostedAppServer(() => rpc().getThreadExecutionState(conversationId));
    if (state == null) throw new Error("当前会话尚未加载，请打开该对话后再删除");
    if (state.inProgress === true) throw new Error("当前任务仍在运行，请等待任务结束后再删除");
    await callHostedAppServer(() => rpc().unsubscribeInactiveConversation(conversationId));
    await callHostedAppServer(() => rpc().sendRequest("thread/unsubscribe", { threadId: conversationId }));
    // 会话缓存会在恢复前丢弃。先启动工作目录读取，让它与文件删除并行，
    // 但仍在确认退订完成后才发起，避免读取正在释放的会话状态。
    // 此阶段退订已生效，绝不能因预读异常中断而使会话停留在未恢复状态。
    let cwd = null;
    try {
      const client = rpc();
      if (typeof client?.getConversationCwd === "function") {
        cwd = callHostedAppServer(() => client.getConversationCwd(conversationId)).then(
          (value) => ({ ok: true, value, client }),
          (error) => ({ ok: false, error, client }),
        );
      }
    } catch {
      cwd = null;
    }
    return { conversationId, cwd };
  };
  const finishHostedMessageDeletion = async (
    rpc,
    conversationId,
    messageIds = [],
    preparation = null,
    { deferRefresh = false } = {},
  ) => {
    let cwd;
    if (preparation?.conversationId === conversationId && preparation.cwd) {
      const prefetched = await preparation.cwd;
      if (prefetched.ok) {
        cwd = prefetched.value;
      } else {
        // 仅当宿主已重连到新的 RPC 存根时才重试一次；同一存根上的业务失败直接透传。
        let currentClient = null;
        try {
          currentClient = rpc();
        } catch {
          currentClient = null;
        }
        if (
          currentClient
          && currentClient !== prefetched.client
          && typeof currentClient.getConversationCwd === "function"
        ) {
          cwd = await callHostedAppServer(() => currentClient.getConversationCwd(conversationId));
        } else {
          throw prefetched.error;
        }
      }
    } else {
      cwd = await callHostedAppServer(() => rpc().getConversationCwd(conversationId));
    }
    if (messageIds.length) {
      // 宿主恢复和后台补读都会把已载入的旧轮次并回来，正在查看时也不会清空。
      // 先丢弃旧缓存，再显式恢复改写后的历史；刷新列表本身不会重新载入正文。
      await callHostedAppServer(() => rpc().discardConversationFromCache(conversationId));
    }
    const result = await callHostedAppServer(() => rpc().resumeConversation({
      conversationId,
      model: null,
      reasoningEffort: null,
      workspaceRoots: [cwd || "/"],
    }));
    if (result?.status !== "ready") throw new Error("Codex 暂时无法重新载入当前对话");
    if (messageIds.length) {
      const refresh = callHostedAppServer(() => rpc().refreshRecentConversations());
      if (deferRefresh) {
        refresh.catch((error) => {
          if (disposed) return;
          const message = error instanceof Error ? error.message : String(error);
          showRuntimeToast(`会话列表刷新失败：${message}`, "error");
        });
      } else {
        await refresh;
      }
    }
  };

  // 每次调用都重新读取连接信号：宿主重连会换存根，不能继续用已断开的旧连接。
  const hostedAppServerManagers = new WeakMap();
  // 重新注入时旧脚本缓存的适配器可能缺少新方法，只信任本次脚本创建的实例。
  const ownHostedAppServerManagers = new WeakSet();
  const buildHostedAppServerManager = (rpc) => {
    const pendingDeletionPreparations = new Map();
    const manager = {
      codeyHostedAppServerManager: true,
      sendRequest: (method, params) => callHostedAppServer(() => (
        params === undefined ? rpc().sendRequest(method) : rpc().sendRequest(method, params)
      )),
      refreshRecentConversations: () => callHostedAppServer(() => rpc().refreshRecentConversations()),
      codeyReconcileCompletedConversation: (params) => reconcileHostedConversation(rpc, params),
      codeyPrepareMessageDeletion: async (conversationId) => {
        const preparation = await prepareHostedMessageDeletion(rpc, conversationId);
        pendingDeletionPreparations.set(conversationId, preparation);
        return preparation;
      },
      codeyFinishMessageDeletion: async (conversationId, messageIds, options) => {
        const preparation = pendingDeletionPreparations.get(conversationId) || null;
        try {
          return await finishHostedMessageDeletion(rpc, conversationId, messageIds, preparation, options);
        } finally {
          pendingDeletionPreparations.delete(conversationId);
        }
      },
    };
    ownHostedAppServerManagers.add(manager);
    return manager;
  };
  const localHostedRpcStub = () => {
    const client = window.__codeyAppServerRequestClients?.get?.("local");
    return isAppServerRpcStub(client) ? client : null;
  };
  let requestClientsHostedManager = null;
  const hostedAppServerManagerFromRequestClients = () => {
    if (!localHostedRpcStub()) return null;
    if (!requestClientsHostedManager) {
      requestClientsHostedManager = buildHostedAppServerManager(() => {
        const stub = localHostedRpcStub();
        if (!stub) throw new Error("Codex 宿主会话接口未连接");
        return stub;
      });
    }
    return requestClientsHostedManager;
  };
  const hostedAppServerManager = (scope, family, hostId) => {
    const cached = hostedAppServerManagers.get(family);
    if (cached) return cached;
    const rpc = () => {
      const state = scope.get(family, hostId);
      if (!hostedAppServerConnection(state, hostId)) throw new Error("Codex 宿主会话接口未连接");
      return state.client.rpc;
    };
    const manager = buildHostedAppServerManager(rpc);
    hostedAppServerManagers.set(family, manager);
    return manager;
  };

  const cachedAppServerManagerFromScope = (scope, hostId) => {
    if (hostId !== "local") return null;
    const connections = new Set();
    const seenFamilies = new Set();
    const nodes = new Set([scope.node, ...scope.chain?.values?.() || []]);
    for (const node of nodes) {
      for (const [family, bindings] of node?.familyBindings?.entries?.() || []) {
        // Read existing local bindings only; probing unused families can
        // create deferred RPC connections.
        if (family?.kind !== "signal-family" || !bindings?.has?.(hostId) || seenFamilies.has(family)) continue;
        seenFamilies.add(family);
        try {
          const manager = scope.get(family, hostId);
          if (hostedAppServerConnection(manager, hostId)) {
            connections.add(family);
          }
        } catch {
          continue;
        }
      }
    }
    return connections.size === 1
      ? hostedAppServerManager(scope, connections.values().next().value, hostId)
      : null;
  };

  const managerSessionController = (manager) => {
    const hostedDeletion = ownHostedAppServerManagers.has(manager);
    return {
      kind: "manager",
      manager,
      // RPC 存根的任意属性都像函数，宿主删除只认本脚本创建的适配器。
      prepareMessageDeletion: hostedDeletion
        ? (conversationId) => manager.codeyPrepareMessageDeletion(conversationId) : null,
      finishMessageDeletion: hostedDeletion
        ? (conversationId, messageIds, options) => manager.codeyFinishMessageDeletion(conversationId, messageIds, options) : null,
      reloadsConversationAfterDeletion: hostedDeletion,
      refreshRecentConversations: typeof manager.refreshRecentConversations === "function"
        ? () => manager.refreshRecentConversations() : null,
      reconcileCompletedConversation: typeof manager.codeyReconcileCompletedConversation === "function"
        ? (payload) => manager.codeyReconcileCompletedConversation(payload)
        : null,
    };
  };

  const sessionControllerLooksUsable = (controller, feature = "session") => {
    if (!controller) return false;
    if (controller.manager === requestClientsHostedManager && !localHostedRpcStub()) return false;
    if (feature === "usage" || feature === "mcpReload") return typeof controller.manager?.sendRequest === "function";
    if (feature === "reconcile") return sessionControllerCanReconcileCompletedConversation(controller);
    const methods = feature === "deleteMessages"
      ? ["prepareMessageDeletion", "finishMessageDeletion"]
      : feature === "refresh" ? ["refreshRecentConversations"] : [];
    return methods.length ? methods.every((method) => typeof controller[method] === "function")
      : controller.kind === "manager";
  };

  const capabilityProbes = new Map();
  const capabilityLabels = { usage: "官方额度读取", mcpReload: "MCP 配置刷新", reconcile: "完成状态同步", deleteMessages: "消息删除", refresh: "会话列表刷新", session: "会话管理" };
  const capabilityMessage = (feature) => `当前 Codex 暂不支持${capabilityLabels[feature] || "此功能"}，请稍后重试`;
  const pageCapabilities = Object.create(null);
  window.__codeyPageCapabilities = pageCapabilities;
  const publishCapability = (feature, available) => {
    if (disposed) return;
    pageCapabilities[feature] = {
      status: available ? "available" : "unavailable",
      message: available ? "" : capabilityMessage(feature),
    };
  };
  const unavailableCapability = (feature) => {
    publishCapability(feature, false);
    const error = new Error(capabilityMessage(feature));
    error.code = "codey_capability_unavailable";
    return error;
  };

  const sessionControllerCanReconcileCompletedConversation = (controller) => (
    controller?.kind === "manager"
    && typeof controller.reconcileCompletedConversation === "function"
  );

  const discoverCodexSessionController = async (feature) => {
    if (disposed) throw unavailableCapability(feature);
    // Rebuild wrappers so methods added by a late renderer patch become usable.
    if (window.__codeyCodexSessionController?.manager) {
      window.__codeyCodexSessionController = managerSessionController(window.__codeyCodexSessionController.manager);
    }
    if (sessionControllerLooksUsable(window.__codeyCodexSessionController, feature)) {
      return window.__codeyCodexSessionController;
    }
    const cachedManager = hostedAppServerManagerFromRequestClients()
      || appServerManagerFromReact(cachedAppServerManagerFromScope);
    const cachedController = cachedManager && managerSessionController(cachedManager);
    if (sessionControllerLooksUsable(cachedController, feature)) {
      window.__codeyCodexSessionController = cachedController;
      return cachedController;
    }
    throw unavailableCapability(feature);
  };
  const loadCodexSessionController = async ({ requireCompletionReconcile = false, feature = "session" } = {}) => {
    if (requireCompletionReconcile) feature = "reconcile";
    if (disposed) throw unavailableCapability(feature);
    const cached = window.__codeyCodexSessionController;
    const current = cached?.manager ? managerSessionController(cached.manager) : cached;
    if (sessionControllerLooksUsable(current, feature)) {
      window.__codeyCodexSessionController = current;
      capabilityProbes.delete(feature);
      publishCapability(feature, true);
      return current;
    }
    const state = capabilityProbes.get(feature) || { failures: 0, retryAt: 0, pending: null };
    capabilityProbes.set(feature, state);
    if (state.pending) return state.pending;
    if (Date.now() < state.retryAt) throw unavailableCapability(feature);
    const discover = () => discoverCodexSessionController(feature);
    // MCP 刷新由宿主 CDP 预算约束；5 秒发现上限会让慢机或尚未 hydrate 的
    // 页面在导入/启停后误报失败，只能重启 Codex。
    state.pending = (feature === "mcpReload"
      ? Promise.resolve().then(discover)
      : waitForNativeSessionOperation(discover)).then((controller) => {
      if (disposed) throw unavailableCapability(feature);
      window.__codeyCodexSessionController = controller;
      state.failures = 0;
      state.retryAt = 0;
      publishCapability(feature, true);
      return controller;
    }, (error) => {
      state.failures += 1;
      // 完成状态同步只是后台修复，由 15 秒定时器和页面事件反复触发；接口长期
      // 不可用时每轮失败发现都要遍历 React 树，上限放宽到 5 分钟。
      const maxRetryMs = feature === "reconcile" ? 300_000 : 30_000;
      state.retryAt = Date.now() + Math.min(maxRetryMs, 1_000 * 2 ** Math.min(state.failures - 1, 9));
      const capabilityError = unavailableCapability(feature);
      // 探测超时、资源导入失败等真实原因要带进抛出的错误里：capability 状态
      // 对用户保持通用文案，但错误日志需要能区分结构漂移和探测失败。
      const reason = String(error?.message || error || "");
      if (reason && reason !== capabilityError.message) {
        capabilityError.message = `${capabilityError.message}（${reason}）`;
      }
      throw capabilityError;
    }).finally(() => { state.pending = null; });
    return state.pending;
  };
  window.__codeyLoadCodexSessionController = loadCodexSessionController;

  const getCodexSessionController = (feature) => loadCodexSessionController({ feature });

  const appServerRequestClient = () => {
    if (typeof window.__codeySharedRuntime?.appServerRequestClient === "function") {
      return window.__codeySharedRuntime.appServerRequestClient();
    }
    const local = window.__codeyAppServerRequestClients?.get("local");
    return typeof local?.sendRequest === "function" ? local : null;
  };

  const readAccountRateLimits = async () => {
    const client = appServerRequestClient();
    if (client) return callHostedAppServer(() => client.sendRequest("account/rateLimits/read"));
    let controller;
    try {
      controller = await getCodexSessionController("usage");
    } catch (error) {
      if (error?.code !== "codey_capability_unavailable") throw error;
      return { status: "unavailable", code: error.code, message: error.message };
    }
    // Managed ChatGPT authentication, token refresh, credential-store access,
    // and request serialization stay inside Codex's own AppServerManager.
    const pending = controller.manager.sendRequest("account/rateLimits/read");
    try {
      return await pending;
    } finally {
      try { pending?.[Symbol.dispose]?.(); } catch {}
    }
  };
  window.__codeyReadAccountRateLimits = readAccountRateLimits;

  const reloadMcpServers = async () => {
    capabilityProbes.delete("mcpReload");
    const sendReload = async (target) => {
      // Codex 协议要求 params 为对象；原生实现会把配置应用到已加载会话的下一轮。
      const pending = target.sendRequest("config/mcpServer/reload", {});
      try {
        await pending;
      } finally {
        try { pending?.[Symbol.dispose]?.(); } catch {}
      }
      publishCapability("mcpReload", true);
      return { ok: true };
    };
    const client = appServerRequestClient();
    // 请求已交给宿主后直接返回结果，避免再经同一连接重复刷新。
    if (client) return sendReload(client);
    const controller = await loadCodexSessionController({ feature: "mcpReload" });
    if (disposed) throw unavailableCapability("mcpReload");
    try {
      return await sendReload(controller.manager);
    } catch (error) {
      window.__codeyCodexSessionController = null;
      throw error;
    }
  };
  window.__codeyReloadMcpServers = reloadMcpServers;

  const reconcileStaleCompletedTask = async () => {
    if (disposed || document.visibilityState === "hidden") return false;
    const now = Date.now();
    if (completionReconcileInFlight) return false;
    const attrCandidate = visibleSessionIdentityValue();
    const candidateChanged = (
      attrCandidate
      && attrCandidate !== completionCandidateSessionId
    );
    // A cheap attribute lookup detects session switches. The geometry-based
    // getSessionId() lookup stays on the throttled/reconcile path.
    if (!candidateChanged && now < completionNextReconcileAt) return false;
    const candidateSessionId = sessionIdentityCandidate();
    completionCandidateSessionId = attrCandidate || candidateSessionId;
    const sessionId = candidateSessionId || getSessionId();
    if (!sessionId) {
      completionReconcileSessionId = "";
      return false;
    }
    if (completionReconcileSessionId !== sessionId) {
      completionReconcileSessionId = sessionId;
      completionNextReconcileAt = 0;
    }
    if (now < completionNextReconcileAt) return false;
    completionReconcileInFlight = true;
    completionNextReconcileAt = now + completedTaskReconcileIntervalMs;
    try {
      return await callNativeCompletionReconcileOperation(async (controller) => {
        if (
          disposed
          || controller?.kind !== "manager"
          || typeof controller.reconcileCompletedConversation !== "function"
          || document.visibilityState === "hidden"
          || getSessionId() !== sessionId
        ) return false;
        const reconciled = await controller.reconcileCompletedConversation({
          conversationId: sessionId,
          model: null,
          serviceTier: null,
          reasoningEffort: null,
          workspaceRoots: [],
          collaborationMode: null,
          showThreadGoalResumeConfirmation: false,
        });
        return reconciled === true
          && !disposed
          && document.visibilityState !== "hidden"
          && getSessionId() === sessionId;
      });
    } catch {
      // Asset discovery can race renderer patch injection. Retry on the next
      // lifecycle or DOM event instead of waiting for the 15 s interval.
      completionNextReconcileAt = Date.now() + 1_000;
      return false;
    } finally {
      completionReconcileInFlight = false;
      // A navigation event can arrive while the previous task is reconciling.
      // Check the newly visible task as soon as that operation settles.
      if (!disposed && getSessionId() !== sessionId) {
        completionNextReconcileAt = 0;
        void reconcileStaleCompletedTask();
      }
    }
  };

  const waitForNativeSessionOperation = (operation) => new Promise((resolve, reject) => {
    const timer = window.setTimeout(() => reject(new Error("Codex 会话接口响应超时")), 5_000);
    Promise.resolve().then(operation).then(resolve, reject).finally(() => window.clearTimeout(timer));
  });

  const callNativeCompletionReconcileOperation = async (operation) => {
    const controller = await loadCodexSessionController({ requireCompletionReconcile: true });
    return waitForNativeSessionOperation(() => operation(controller));
  };

  const refreshRecentLocalSessions = async () => {
    try {
      const controller = await getCodexSessionController("refresh");
      await waitForNativeSessionOperation(() => controller.refreshRecentConversations());
      return true;
    } catch {
      return false;
    }
  };

  const importSessionFile = async (projectPath, file, button) => {
    button.disabled = true;
    button.dataset.busy = "true";
    let transferId = "";
    try {
      const start = await callBridge("/session/import/start", {});
      if (start?.status === "failed") {
        throw new Error(start.message || "无法准备会话导入");
      }
      if (start?.status !== "ready" || !start.transferId || !start.chunkSize) {
        throw new Error("导入准备结果不完整");
      }
      transferId = start.transferId;
      const chunkSize = Number(start.chunkSize);
      if (!Number.isSafeInteger(chunkSize) || chunkSize <= 0) {
        throw new Error("导入分块大小无效");
      }
      const fileSize = Number(file?.size);
      if (
        Number.isFinite(fileSize)
        && Number.isFinite(Number(start.maxBytes))
        && fileSize > Number(start.maxBytes)
      ) {
        throw new Error(`导入文件超过 ${Math.floor(Number(start.maxBytes) / 1024 / 1024)} MB`);
      }

      const sliced = typeof file?.slice === "function" && Number.isSafeInteger(fileSize) && fileSize >= 0;
      const buffer = sliced ? null : typeof file?.arrayBuffer === "function"
        ? new Uint8Array(await file.arrayBuffer())
        : new TextEncoder().encode(await file.text());
      const size = buffer ? buffer.byteLength : fileSize;
      if (!size) throw new Error("导入文件为空");
      let offset = 0;
      while (offset < size) {
        const end = Math.min(offset + chunkSize, size);
        const bytes = buffer
          ? buffer.subarray(offset, end)
          : new Uint8Array(await file.slice(offset, end).arrayBuffer());
        if (bytes.length !== end - offset) {
          throw new Error("导入文件读取不完整，请重新选择文件");
        }
        const progress = await callBridge("/session/import/chunk", {
          transferId,
          offset,
          data: encodeBase64Bytes(bytes),
        });
        if (progress?.status === "failed") {
          throw new Error(progress.message || "写入导入分块失败");
        }
        if (progress?.status !== "ok" || progress.nextOffset !== end) {
          throw new Error("导入分块进度不一致");
        }
        offset = end;
      }

      const result = await callBridge("/session/import/finish", {
        transferId,
        projectPath,
      });
      if (result?.status === "failed") {
        throw new Error(result.message || "未知错误");
      }
      if (result?.status !== "imported" || !result.sessionId) {
        throw new Error("导入结果不完整");
      }
      transferId = "";
      const refreshed = await refreshRecentLocalSessions();
      showRuntimeToast(result.message || "会话数据已导入");
      if (!disposed && !refreshed) window.setTimeout(() => {
        if (!disposed) location.reload();
      }, 700);
    } catch (error) {
      showRuntimeToast(`导入失败：${error instanceof Error ? error.message : String(error)}`, "error");
    } finally {
      if (transferId) {
        void callBridge("/session/import/abort", { transferId }).catch(() => {});
      }
      button.disabled = false;
      delete button.dataset.busy;
    }
  };

  const chooseSessionImportFile = (projectPath, button) => {
    const input = document.createElement("input");
    input.type = "file";
    input.accept = ".json,application/json";
    input.hidden = true;
    input.addEventListener("change", () => {
      const file = input.files?.[0];
      input.remove();
      if (file) void importSessionFile(projectPath, file, button);
    }, { once: true });
    document.body.appendChild(input);
    input.click();
    window.setTimeout(() => {
      if (!input.files?.length) input.remove();
    }, 60_000);
  };

  const installProjectImportButtons = (root = document) => {
    const targets = [];
    queryWithin(root,
      "[data-app-action-sidebar-project-row][data-app-action-sidebar-project-id]",
    ).forEach((project) => {
      if (!(project instanceof HTMLElement) || project.querySelector(`[${projectImportAttribute}]`)) return;
      const projectPath = projectPathFromRow(project);
      if (!projectPath) return;
      const { actionControl, right } = measureProjectImportPlacement(project);
      targets.push({ actionControl, project, projectPath, right });
    });
    targets.forEach(({ actionControl, project, projectPath, right }) => {
      project.dataset.codeyProjectPath = projectPath;
      const button = document.createElement("button");
      button.type = "button";
      button.setAttribute(projectImportAttribute, "true");
      button.setAttribute("aria-label", "导入会话数据到此项目");
      inheritNativeButtonClass(button, actionControl);
      button.innerHTML = projectImportIcon;
      wrapNativeButtonIcon(button, actionControl);
      attachSidebarActionTooltip(button, "导入会话数据到此项目");
      const refreshPosition = () => positionProjectImportButton(project, button);
      project.addEventListener("mouseenter", refreshPosition);
      project.addEventListener("focusin", refreshPosition);
      if (right > 0) button.style.right = `${right}px`;
      ["pointerdown", "mousedown", "mouseup", "touchstart"].forEach((eventName) => {
        button.addEventListener(eventName, stopSidebarActionEvent, true);
      });
      button.addEventListener("click", (event) => {
        stopSidebarActionEvent(event);
        chooseSessionImportFile(projectPath, button);
      }, true);
      project.appendChild(button);
    });
  };

  const nativeTaskControlSelector = "button[aria-label], button[title], button[data-testid]";
  const nativeTaskControlIsRunning = (button) => {
    if (!(button instanceof HTMLElement) || button.disabled) return false;
    const label = [
      button.getAttribute("aria-label"),
      button.getAttribute("title"),
    ].filter(Boolean).join(" ").trim().toLowerCase();
    const testId = String(button.getAttribute("data-testid") || "").trim().toLowerCase();
    const runningLabel = label === "停止"
      || label.includes("停止生成")
      || label.includes("停止回答")
      || label === "stop"
      || label.includes("stop generating")
      || label.includes("stop response");
    const runningTestId = /(?:^|[-_])(?:stop|cancel)(?:[-_](?:generating|generation|response|task|turn))?(?:[-_]button)?$/.test(testId)
      || /(?:^|[-_])(?:generating|generation|response|task|turn)[-_](?:stop|cancel)(?:[-_]button)?$/.test(testId);
    return (runningLabel || runningTestId) && button.getClientRects().length > 0;
  };
  const isTaskRunning = () => [...document.querySelectorAll(nativeTaskControlSelector)]
    .some(nativeTaskControlIsRunning);

  // Codex owns permanent deletion: the row menu knows the conversation and the
  // host, so the injected icon reuses that action instead of deleting through
  // the backend on its own.
  const sessionDeleteMenuItemId = "delete-thread";

  const sidebarRowMenuItems = async (row) => {
    const fiberKey = Object.keys(row).find((key) => key.startsWith("__reactFiber$"));
    for (let fiber = fiberKey ? row[fiberKey] : null; fiber; fiber = fiber.return) {
      const getItems = fiber.memoizedProps?.getItems;
      if (typeof getItems !== "function") continue;
      try {
        const items = await getItems();
        if (Array.isArray(items)) return items;
      } catch {
        return null;
      }
    }
    return null;
  };

  const findMenuItemById = (items, id) => {
    for (const item of items || []) {
      if (!item || item.type === "separator") continue;
      if (item.id === id) return item;
      const nested = Array.isArray(item.submenu) ? findMenuItemById(item.submenu, id) : null;
      if (nested) return nested;
    }
    return null;
  };

  // #60607 / #61121: 单条/批量硬删除会话时，同步移除关联的内置浏览器侧栏容器与内嵌 <webview>，
  // 并调用渲染层浏览器侧栏会话清理钩子，释放后台进程内存、标签页状态与播放中的音频。
  const browserSidebarConversationAttribute = "data-browser-sidebar-conversation-id";
  const normalizeConversationIdValue = (value) => (
    String(value || "").trim().replace(/^local:/, "").trim()
  );

  const destroyBrowserWebviewElement = (webview) => {
    if (!webview || typeof webview !== "object") return;
    try { webview.setAudioMuted?.(true); } catch {}
    try { webview.stop?.(); } catch {}
    try {
      if (typeof webview.loadURL === "function") webview.loadURL("about:blank");
    } catch {}
    try { webview.setAttribute?.("src", "about:blank"); } catch {}
    try { if ("src" in webview) webview.src = "about:blank"; } catch {}
    try { webview.remove?.(); } catch {}
  };

  const cleanupDeletedSessionWebviews = (conversationIds) => {
    const rawList = Array.isArray(conversationIds) || conversationIds instanceof Set
      ? [...conversationIds]
      : [conversationIds];
    const targetIds = new Set(
      rawList.map(normalizeConversationIdValue).filter(Boolean),
    );
    if (!targetIds.size) return 0;
    const matchesTargetConversation = (element) => {
      if (!element || typeof element.getAttribute !== "function") return false;
      const candidateId = normalizeConversationIdValue(element.getAttribute(browserSidebarConversationAttribute));
      return Boolean(candidateId && targetIds.has(candidateId));
    };
    const isWebviewElement = (element) => String(element?.tagName || "").toUpperCase() === "WEBVIEW";
    const matchedContainers = new Set();
    const matchedWebviews = new Set();
    for (const element of collectMatchingElements(`[${browserSidebarConversationAttribute}]`)) {
      if (!matchesTargetConversation(element)) continue;
      if (isWebviewElement(element)) {
        matchedWebviews.add(element);
        continue;
      }
      const innerWebviews = queryWithin(element, "webview");
      const remaining = innerWebviews.filter((webview) => {
        const id = normalizeConversationIdValue(webview.getAttribute?.(browserSidebarConversationAttribute));
        return Boolean(id && !targetIds.has(id));
      });
      for (const webview of innerWebviews) {
        if (!remaining.includes(webview)) matchedWebviews.add(webview);
      }
      if (!remaining.length) matchedContainers.add(element);
    }
    for (const webview of collectMatchingElements("webview")) {
      if (matchesTargetConversation(webview)) matchedWebviews.add(webview);
    }
    for (const webview of matchedWebviews) {
      destroyBrowserWebviewElement(webview);
    }
    for (const container of matchedContainers) {
      try { container.remove?.(); } catch {}
    }
    for (const id of targetIds) {
      try { globalThis.__codeyDisposeBrowserSidebarConversation?.(id); } catch {}
    }
    return matchedContainers.size || matchedWebviews.size;
  };

  const extractDeleteDialogSessionIds = (dialogElement) => {
    const ids = new Set();
    if (!dialogElement || typeof dialogElement !== "object") return ids;
    const keys = Object.keys(dialogElement).filter((key) => (
      key.startsWith("__reactFiber$") || key.startsWith("__reactProps$")
    ));
    for (const key of keys) {
      let current = dialogElement[key];
      for (let depth = 0; current && depth < 24; depth += 1) {
        const props = current.memoizedProps ?? current.pendingProps ?? current;
        if (Array.isArray(props?.threads)) {
          for (const entry of props.threads) {
            const id = normalizeConversationIdValue(
              typeof entry === "string" ? entry : (entry?.threadId ?? entry?.conversationId),
            );
            if (id) ids.add(id);
          }
        } else {
          const single = normalizeConversationIdValue(props?.threadId ?? props?.conversationId);
          const typeName = String(current.type?.displayName || current.type?.name || "");
          if (single && /delete/i.test(typeName)) ids.add(single);
        }
        current = current.return;
      }
    }
    return ids;
  };

  const collectSidebarTargetSessionIds = (row) => {
    const ids = new Set();
    const rows = Array.isArray(row) ? row : [row];
    for (const entry of rows) {
      const id = normalizeConversationIdValue(entry?.getAttribute?.("data-app-action-sidebar-thread-id"));
      if (id) ids.add(id);
      if (
        entry?.getAttribute?.("data-app-action-sidebar-thread-selected") === "true"
        || entry?.getAttribute?.("aria-selected") === "true"
      ) {
        for (const selected of collectMatchingElements(
          '[data-app-action-sidebar-thread-selected="true"][data-app-action-sidebar-thread-id], [aria-selected="true"][data-app-action-sidebar-thread-id]',
        )) {
          const selectedId = normalizeConversationIdValue(selected.getAttribute?.("data-app-action-sidebar-thread-id"));
          if (selectedId) ids.add(selectedId);
        }
      }
    }
    return ids;
  };

  const findOpenDeleteDialog = () => {
    const dialogs = collectMatchingElements("dialog, [role=dialog], [role=alertdialog]")
      .filter((element) => element instanceof HTMLElement && element.isConnected !== false);
    return dialogs.at(-1) || null;
  };

  let pendingSessionDeleteDialog = null;
  let confirmedSessionDeletes = null;

  const flushConfirmedSessionDeletes = () => {
    if (!confirmedSessionDeletes) return;
    const { dialog, sessionIds } = confirmedSessionDeletes;
    if (!dialog || dialog.isConnected === false || !dialog.parentElement) {
      confirmedSessionDeletes = null;
      cleanupDeletedSessionWebviews(sessionIds);
      return;
    }
    const cleaned = [];
    for (const id of sessionIds) {
      const stillMounted = collectMatchingElements("[data-app-action-sidebar-thread-id]").some(
        (thread) => thread.isConnected !== false
          && Boolean(thread.parentElement)
          && normalizeConversationIdValue(thread.getAttribute?.("data-app-action-sidebar-thread-id")) === id,
      );
      if (!stillMounted) cleaned.push(id);
    }
    if (cleaned.length) {
      cleaned.forEach((id) => sessionIds.delete(id));
      cleanupDeletedSessionWebviews(cleaned);
      if (!sessionIds.size) confirmedSessionDeletes = null;
    }
  };

  const recordDeleteDialogConfirmation = (dialog) => {
    const ids = extractDeleteDialogSessionIds(dialog);
    if (pendingSessionDeleteDialog?.dialog === dialog) {
      pendingSessionDeleteDialog.sessionIds.forEach((id) => ids.add(id));
    }
    if (!ids.size) return;
    confirmedSessionDeletes = { dialog, sessionIds: ids };
    pendingSessionDeleteDialog = null;
    Promise.resolve().then(() => {
      if (!disposed) flushConfirmedSessionDeletes();
    });
    window.setTimeout?.(() => {
      if (!disposed) flushConfirmedSessionDeletes();
    }, 0);
  };

  const handleDeleteDialogSubmitCapture = (event) => {
    if (disposed) return;
    const target = event?.target instanceof HTMLElement ? event.target : null;
    const dialog = target?.closest?.("dialog, [role=dialog], [role=alertdialog]");
    if (!dialog) return;
    recordDeleteDialogConfirmation(dialog);
  };

  const handleDeleteDialogClickCapture = (event) => {
    if (disposed) return;
    const target = event?.target instanceof HTMLElement ? event.target : event?.target?.parentElement;
    const button = target?.closest?.("button, [role=button]");
    if (!(button instanceof HTMLElement) || button.disabled) return;
    const dialog = button.closest?.("dialog, [role=dialog], [role=alertdialog]");
    if (!dialog) return;
    const isSubmitButton = button.getAttribute("type") === "submit" || button.type === "submit";
    const label = String(button.getAttribute("aria-label") || button.textContent || "").replace(/\s+/g, " ").trim();
    if (!isSubmitButton && !/^(?:delete|删除|刪除|永久删除|永久刪除)$/i.test(label)) return;
    recordDeleteDialogConfirmation(dialog);
  };

  const openOfficialSessionDelete = async (row) => {
    if (disposed) return false;
    const targetRow = Array.isArray(row) ? row[0] : row;
    const targetIds = collectSidebarTargetSessionIds(row);
    try {
      const menuItem = findMenuItemById(await sidebarRowMenuItems(targetRow), sessionDeleteMenuItemId);
      if (disposed) return false;
      if (typeof menuItem?.onSelect === "function" && !menuItem.disabled) {
        const dialogBefore = findOpenDeleteDialog();
        await menuItem.onSelect();
        const dialogAfter = findOpenDeleteDialog();
        if (dialogAfter && dialogAfter !== dialogBefore) {
          extractDeleteDialogSessionIds(dialogAfter).forEach((id) => targetIds.add(id));
          pendingSessionDeleteDialog = { dialog: dialogAfter, sessionIds: targetIds };
        } else if (targetIds.size) {
          cleanupDeletedSessionWebviews(targetIds);
        }
        return true;
      }
    } catch {
      if (!disposed) showRuntimeToast("无法打开 Codex 永久删除确认，请重试", "error");
      return false;
    }
    showRuntimeToast("当前 Codex 版本未提供永久删除入口", "error");
    return false;
  };

  const archiveSemanticTokenPattern = /(?:^|[^A-Za-z])(?:[Uu][Nn])?[Aa]rchive(?=$|[^a-z])/;
  const archiveControlLabelPattern = /归档|取消归档|封存|取消封存|\barchive\b|\bunarchive\b/i;
  const archiveControlReactIds = new Set([
    "sidebarElectron.archiveThread",
    "sidebarElectron.archiveThreadShort",
    "sidebarElectron.archivedTasks.unarchiveLabel",
    "thread-unarchive-action",
    "archive-task",
    "archive-thread",
    "archive-chatgpt-conversation",
  ]);
  const pinOrNonArchiveSemanticTokenPattern = /(?:^|[^A-Za-z])(?:[Uu][Nn])?[Pp]in(?=$|[^a-z])/;
  const pinOrNonArchiveLabelPattern = /^(?:(?:取消)?(?:置顶|釘選|固定)|(?:un)?pin(?:\s|$))/i;
  const pinOrNonArchiveReactIds = new Set([
    "sidebarElectron.pinThread",
    "sidebarElectron.unpinThread",
    "sidebarElectron.pinThreadShort",
    "sidebarElectron.unpinThreadShort",
    "pin-thread",
    "unpin-thread",
    "pin-chatgpt-conversation",
    "unpin-chatgpt-conversation",
    "codex.taskRowLayout.confirm",
  ]);

  const isThreadRowLevelFiberProps = (props) => Boolean(
    props
    && typeof props === "object"
    && (
      "statusState" in props
      || "dataAttributes" in props
      || "indicatorHoverNode" in props
      || "indicatorRestNode" in props
      || "onContextMenu" in props
      || "renderActions" in props
      || "isGrouped" in props
      || "threadKey" in props
      || "conversationId" in props
      || "sidebarThreadKey" in props
    ),
  );

  const isPinOrConfirmFiberProps = (props) => Boolean(
    props
    && typeof props === "object"
    && (
      typeof props.onPin === "function"
      || typeof props.onUnpin === "function"
      || typeof props.isPinned === "boolean"
      || typeof props.onConfirm === "function"
    ),
  );

  const isMultiActionArchiveWrapperProps = (props) => Boolean(
    props
    && typeof props === "object"
    && (
      "pinAction" in props
      || "getMenuItems" in props
      || "retainArchiveAction" in props
      || "primaryAction" in props
    ),
  );

  const isRowActionMenuButtonProps = (props) => Boolean(
    props
    && typeof props === "object"
    && typeof props.getItems === "function"
    && (
      "onBeforeOpen" in props
      || "awaitBeforeOpen" in props
      || "ariaLabel" in props
      || "openOnPointerDown" in props
    ),
  );

  const matchActionItemInList = (actions, seenKeys, controlLabel, hasSiblingSlots) => {
    const validActions = actions.filter((action) => action && typeof action === "object");
    if (!validActions.length) return null;
    const keyMatch = validActions.find((action) => (
      typeof action.id === "string" && seenKeys.has(action.id)
    ));
    if (keyMatch) return keyMatch;
    if (controlLabel) {
      const labelMatches = validActions.filter((action) => (
        typeof action.ariaLabel === "string"
        && action.ariaLabel.replace(/\s+/g, " ").trim() === controlLabel
      ));
      if (labelMatches.length === 1) return labelMatches[0];
    }
    if (validActions.length === 1 && !hasSiblingSlots) {
      return validActions[0];
    }
    return null;
  };

  const inspectArchiveControlFiber = (control, thread) => {
    if (control.getAttribute("aria-haspopup") != null) return false;
    const controlLabel = normalizedAriaLabel(control);
    const seenKeys = new Set();
    let matchedPrimaryAction = false;
    let sawActionsContainer = false;
    let fiber = reactFiberFromElement(control);
    for (let depth = 0; fiber && depth <= 12; depth += 1, fiber = fiber.return) {
      if (depth > 0 && fiber.stateNode === thread) break;
      if (typeof fiber.key === "string" && fiber.key) {
        seenKeys.add(fiber.key);
        if (pinOrNonArchiveSemanticTokenPattern.test(fiber.key)) return false;
      }
      const props = fiber.memoizedProps;
      if (!props || typeof props !== "object") continue;
      if (isThreadRowLevelFiberProps(props)) break;
      if (isPinOrConfirmFiberProps(props) || isRowActionMenuButtonProps(props)) return false;

      if (Array.isArray(props.actions)) {
        sawActionsContainer = true;
        const hasSiblingSlots = props.leadingAction != null || props.trailingAction != null;
        const matchedAction = matchActionItemInList(
          props.actions,
          seenKeys,
          controlLabel,
          hasSiblingSlots,
        );
        if (!matchedAction) {
          if (hasSiblingSlots || props.actions.length > 0) return false;
          continue;
        }
        const actionId = typeof matchedAction.id === "string" ? matchedAction.id : "";
        if (actionId && pinOrNonArchiveSemanticTokenPattern.test(actionId)) return false;
        if (actionId && archiveSemanticTokenPattern.test(actionId)) return true;
        if (actionId === "thread-primary-action") {
          matchedPrimaryAction = true;
          continue;
        }
        return false;
      }

      if (isMultiActionArchiveWrapperProps(props)) {
        if (!matchedPrimaryAction) return false;
        return Boolean(
          typeof props.archive === "function"
          || typeof props.onArchive === "function"
          || (typeof props.archiveAriaLabel === "string" && props.archiveAriaLabel.trim().length > 0),
        );
      }

      if (matchedPrimaryAction) {
        if (
          typeof props.archive === "function"
          || typeof props.onArchive === "function"
          || (typeof props.archiveAriaLabel === "string" && props.archiveAriaLabel.trim().length > 0)
        ) {
          return true;
        }
        continue;
      }

      if (
        !sawActionsContainer
        && (
          typeof props.onArchive === "function"
          || (typeof props.archiveAriaLabel === "string" && props.archiveAriaLabel.trim().length > 0)
        )
      ) {
        return true;
      }
    }
    return null;
  };

  const isDefinitelyNonArchiveControl = (control, thread) => {
    if (control.getAttribute("aria-haspopup") != null) return true;
    const semanticAttr = [
      control.getAttribute("data-testid"),
      control.getAttribute("data-app-action"),
    ].filter(Boolean).join(" ");
    if (semanticAttr && pinOrNonArchiveSemanticTokenPattern.test(semanticAttr)) return true;
    const label = [
      control.getAttribute("aria-label"),
      control.getAttribute("title"),
      control.textContent,
    ].filter(Boolean).join(" ").replace(/\s+/g, " ").trim();
    if (label && pinOrNonArchiveLabelPattern.test(label)) return true;
    if (inspectArchiveControlFiber(control, thread) === false) return true;
    if (
      reactInternalGraphIncludes(
        control,
        (value) => pinOrNonArchiveReactIds.has(value),
        { ancestorDepth: 2, maxDepth: 6 },
      )
    ) {
      return true;
    }
    return false;
  };

  const isTrailingArchiveSlotControl = (control, thread) => {
    if (control.getAttribute("aria-haspopup") != null) return false;
    const ariaLabel = normalizedAriaLabel(control);
    const visibleText = String(control.textContent || "").trim();
    if (!ariaLabel || visibleText) return false;
    let slot = control.parentElement;
    for (let depth = 0; slot && slot !== thread && depth < 3; depth += 1, slot = slot.parentElement) {
      const className = String(slot.getAttribute?.("class") || slot.className || "");
      const hasTrailingHoverClasses = (
        /\bend-0\b/.test(className)
        && /\bjustify-end\b/.test(className)
        && /group-hover:opacity-100/.test(className)
      );
      if (!hasTrailingHoverClasses) continue;
      const slotButtons = [...slot.querySelectorAll("button, [role=button]")]
        .filter((candidate) => (
          candidate instanceof HTMLElement
          && !candidate.hasAttribute(sessionExportAttribute)
          && !candidate.hasAttribute(sessionDeleteAttribute)
        ));
      return slotButtons.length === 1 && slotButtons[0] === control;
    }
    return false;
  };

  const findArchiveControl = (thread) => {
    const candidates = [...thread.querySelectorAll("button, [role=button]")]
      .filter((control) => (
        control instanceof HTMLElement
        && !control.hasAttribute(sessionExportAttribute)
        && !control.hasAttribute(sessionDeleteAttribute)
        && !control.hasAttribute("data-app-action-sidebar-thread-row")
      ));
    if (!candidates.length) return undefined;

    const attrMatch = candidates.find((control) => {
      const semanticAttr = [
        control.getAttribute("data-testid"),
        control.getAttribute("data-app-action"),
      ].filter(Boolean).join(" ");
      return Boolean(semanticAttr && archiveSemanticTokenPattern.test(semanticAttr));
    });
    if (attrMatch) return attrMatch;

    const fiberMatch = candidates.find((control) => {
      const verdict = inspectArchiveControlFiber(control, thread);
      if (verdict === true) return true;
      if (verdict === false) return false;
      if (isDefinitelyNonArchiveControl(control, thread)) return false;
      return reactInternalGraphIncludes(
        control,
        (value) => archiveControlReactIds.has(value),
        { ancestorDepth: 2, maxDepth: 6 },
      );
    });
    if (fiberMatch) return fiberMatch;

    const labelMatch = candidates.find((control) => {
      if (isDefinitelyNonArchiveControl(control, thread)) return false;
      const descriptor = [
        control.getAttribute("aria-label"),
        control.getAttribute("title"),
        control.textContent,
      ].filter(Boolean).join(" ");
      return archiveControlLabelPattern.test(descriptor);
    });
    if (labelMatch) return labelMatch;

    return candidates.find((control) => (
      !isDefinitelyNonArchiveControl(control, thread)
      && isTrailingArchiveSlotControl(control, thread)
    ));
  };

  const projectActionControls = (project) => [...project.querySelectorAll("button, [role=button]")]
    .filter((control) => {
      if (!(control instanceof HTMLElement) || control.hasAttribute(projectImportAttribute)) return false;
      const className = String(control.getAttribute("class") || "").trim();
      const classes = className.split(/\s+/);
      return Boolean(className) && !classes.includes("sr-only") && control.getClientRects().length > 0;
    });

  const measureProjectImportPlacement = (project) => {
    const controls = projectActionControls(project);
    const actionControl = controls[0];
    const projectRect = project.getBoundingClientRect();
    const actionRects = controls
      .map((control) => control.getBoundingClientRect())
      .filter((rect) => rect.width > 0 && rect.height > 0);
    if (projectRect.width <= 0 || actionRects.length === 0) {
      return { actionControl, right: 0 };
    }
    const leftmostAction = Math.min(...actionRects.map((rect) => rect.left));
    const right = Math.ceil(projectRect.right - leftmostAction + 4);
    return {
      actionControl,
      right: Number.isFinite(right) && right > 0 ? right : 0,
    };
  };

  const positionProjectImportButton = (project, button) => {
    const { right } = measureProjectImportPlacement(project);
    if (right > 0) button.style.right = `${right}px`;
  };

  const installSessionDeleteButtons = (root = document) => {
    const targets = [];
    queryWithin(root,
      "[data-app-action-sidebar-thread-id][data-app-action-sidebar-thread-title]",
    ).forEach((thread) => {
      if (
        !(thread instanceof HTMLElement)
        || thread.querySelector(`[${sessionDeleteAttribute}]`)
      ) return;
      const archiveControl = findArchiveControl(thread);
      if (!(archiveControl instanceof HTMLElement)) return;
      targets.push({
        archiveControl,
        thread,
      });
    });
    targets.forEach(({ archiveControl, thread }) => {
      if (archiveControl.parentElement instanceof HTMLElement && archiveControl.parentElement !== thread) {
        archiveControl.parentElement.setAttribute("data-codey-session-action-row", "true");
      }
      const button = document.createElement("button");
      button.type = "button";
      button.setAttribute(sessionDeleteAttribute, "true");
      button.setAttribute("aria-label", "永久删除");
      inheritNativeButtonClass(button, archiveControl);
      button.innerHTML = sessionDeleteIcon;
      wrapNativeButtonIcon(button, archiveControl);
      attachSidebarActionTooltip(button, "永久删除");
      ["pointerdown", "mousedown", "mouseup", "touchstart"].forEach((eventName) => {
        button.addEventListener(eventName, stopSidebarActionEvent, true);
      });
      button.addEventListener("click", async (event) => {
        stopSidebarActionEvent(event);
        if (button.disabled) return;
        button.disabled = true;
        try {
          await window.__codeySessionToolsInstall?.openOfficialSessionDelete?.(thread);
        } finally {
          button.disabled = false;
        }
      }, true);
      archiveControl.insertAdjacentElement("afterend", button);
    });
  };

  const updateToolbar = ({ includeRows = true } = {}) => {
    const toolbar = document.getElementById(toolbarId);
    if (!toolbar) return;
    const sessionId = selectedLogicalMessageIdsByKey.size ? getSessionId() : "";
    const persistedCount = sessionId ? logicalMessageSelectionGroups(sessionId).length : 0;
    const count = persistedCount || (includeRows ? selectedRows().length : 0);
    const hidden = count === 0;
    if (toolbar.hidden !== hidden) toolbar.hidden = hidden;
    const label = toolbar.querySelector("[data-codey-count]");
    const text = `已选 ${count} 轮`;
    if (label && label.textContent !== text) label.textContent = text;
  };

  const updateSelectionButton = (row) => {
    const anchor = logicalAnchorForMessageRow(row);
    const selected = anchor.classList.contains(selectedClass);
    const button = messageSelectButtons.get(anchor)
      || anchor.querySelector("[data-codey-message-select]");
    if (!button) return;
    button.setAttribute("aria-pressed", selected ? "true" : "false");
    button.textContent = selected ? "✓" : "○";
  };

  const setLogicalRowSelected = (row, selected) => {
    const anchor = logicalAnchorForMessageRow(row);
    rememberLogicalMessageSelection(
      getSessionId(),
      logicalMessageIdsForRow(anchor),
      selected,
    );
    logicalRowsForMessageRow(anchor).forEach((item) => {
      if (selected) item.classList.add(selectedClass);
      else item.classList.remove(selectedClass);
    });
    updateSelectionButton(anchor);
  };

  const syncSelectionGroups = () => {
    const rows = [...document.querySelectorAll("[data-codey-message-id]")]
      .filter(isRenderedSessionElement);
    rows.forEach((row, index) => {
      delete row.dataset.codeySelectedPrevious;
      delete row.dataset.codeySelectedNext;
      if (!row.classList?.contains(selectedClass)) return;
      if (rows[index - 1]?.classList?.contains(selectedClass)) {
        row.dataset.codeySelectedPrevious = "true";
      }
      if (rows[index + 1]?.classList?.contains(selectedClass)) {
        row.dataset.codeySelectedNext = "true";
      }
    });
  };

  const selectRow = (row, event) => {
    const anchor = logicalAnchorForMessageRow(row);
    const rows = logicalSelectionRows();
    if (event?.shiftKey && lastSelectedRow && rows.includes(lastSelectedRow)) {
      const start = rows.indexOf(lastSelectedRow);
      const end = rows.indexOf(anchor);
      rows.slice(Math.min(start, end), Math.max(start, end) + 1).forEach((item) => {
        setLogicalRowSelected(item, true);
      });
    } else {
      setLogicalRowSelected(anchor, !anchor.classList.contains(selectedClass));
    }
    lastSelectedRow = anchor;
    syncSelectionGroups();
    updateToolbar();
  };

  const deleteSelected = async () => {
    if (messageDeleteInFlight) return;
    const rows = selectedRows();
    const sessionId = normalizeThreadSessionId(getSessionId());
    if (sessionId.startsWith("client-new-thread:")) {
      window.alert("尚未获取当前会话的正式 ID，请稍后再试");
      return;
    }
    const selectedGroupsByAnchor = new Map();
    logicalMessageSelectionGroups(sessionId).forEach((messageIds) => {
      if (messageIds[0]) selectedGroupsByAnchor.set(messageIds[0], messageIds);
    });
    rows.forEach((row) => {
      const messageIds = logicalMessageIdsForRow(row);
      if (messageIds[0]) selectedGroupsByAnchor.set(messageIds[0], messageIds);
    });
    const selectedGroups = [...selectedGroupsByAnchor.values()];
    const logicalCount = selectedGroups.length;
    const messageIds = [...new Set(selectedGroups.flat())];
    const physicalRows = [...new Set(rows.flatMap(logicalRowsForMessageRow))];
    if (!sessionId || !messageIds.length) {
      window.alert("无法识别当前会话或尚未选择任何一轮对话");
      return;
    }
    if (isTaskRunning()) {
      window.alert("当前任务仍在运行，请等待任务结束后再删除会话记录");
      return;
    }
    if (!window.confirm(`删除 ${logicalCount} 轮对话？\n无法撤销。`)) return;
    messageDeleteInFlight = true;
    const deleteButton = document.getElementById(toolbarId)?.querySelector?.("[data-codey-delete]");
    if (deleteButton) deleteButton.disabled = true;
    let controller;
    let prepared = false;
    try {
      showRuntimeToast(`正在永久删除 ${logicalCount} 轮对话…`);
      let result;
      try {
        controller = await getCodexSessionController("deleteMessages");
        await controller.prepareMessageDeletion(sessionId);
        prepared = true;
        result = await callBridge("/session/delete-messages", { sessionId, messageIds });
      } catch (error) {
        const message = typeof error?.message === "string" ? error.message : String(error);
        if (error?.code === "codey_capability_unavailable") {
          showRuntimeToast(message, "error");
          return;
        }
        window.alert(`删除失败：${message}`);
        return;
      }
      if (result?.status === "failed") {
        window.alert(`删除失败：${result.message || "未知错误"}`);
        return;
      }
      if (Array.isArray(result?.unsupportedDatabases) && result.unsupportedDatabases.length) {
        window.alert(
          `会话文件已处理，但索引数据库未完成清理：${result.unsupportedDatabases.join("、")}。请退出 Codex 后重试。`,
        );
        return;
      }
      const deleted = Number(result?.deleted || 0);
      if (deleted !== messageIds.length) {
        const partialMessage = logicalCount === messageIds.length
          ? `只永久删除了 ${deleted}/${messageIds.length} 轮对话。`
          : `所选 ${logicalCount} 轮对话包含 ${messageIds.length} 个连续记录片段，只永久删除了 ${deleted} 个。`;
        window.alert(
          deleted
            ? `${partialMessage}页面不会隐藏未确认删除的轮次，请重启 Codex 刷新会话后重试。`
            : "未在会话文件中找到所选轮次，页面不会再假装删除。请更新或重启 Codey 后重试。",
        );
        return;
      }
      const resolvedMessageIds = Array.isArray(result?.resolvedMessageIds)
        && result.resolvedMessageIds.length === messageIds.length
        ? result.resolvedMessageIds.map(normalizeMessageId).filter(Boolean)
        : messageIds;
      const deletedIds = [...new Set([...messageIds, ...resolvedMessageIds])];
      let reloadMask = null;
      try {
        prepared = false;
        if (controller.reloadsConversationAfterDeletion === true) {
          // 先隐藏已删除的轮次再拍静态副本，遮罩期间看到的就是删除后的画面。
          physicalRows.forEach((row) => { row.dataset.codeyHardDeleted = "true"; });
          try { reloadMask = createConversationReloadMask(); } catch { reloadMask = null; }
        }
        await controller.finishMessageDeletion(sessionId, deletedIds, { deferRefresh: true });
        await reloadMask?.settle();
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        window.alert(`消息已永久删除，但页面状态更新失败，请重新打开当前对话。\n\n${message}`);
        return;
      } finally {
        reloadMask?.release();
      }
      forgetLogicalMessageSelections(sessionId, deletedIds);
      forgetLogicalMessageIds(sessionId, deletedIds);
      rememberHardDeletedMessages(sessionId, deletedIds);
      physicalRows.forEach((row) => row.classList.remove(selectedClass));
      lastSelectedRow = null;
      syncSelectionGroups();
      updateToolbar();
      showRuntimeToast(`已永久删除 ${logicalCount} 轮对话`);
    } finally {
      if (prepared) {
        try {
          await controller.finishMessageDeletion(sessionId, []);
        } catch {
          showRuntimeToast("会话状态更新失败，请重新打开当前对话", "error");
        }
      }
      messageDeleteInFlight = false;
      if (deleteButton) deleteButton.disabled = false;
    }
  };

  const mountToolbar = () => {
    if (document.getElementById(toolbarId)) return;
    const toolbar = document.createElement("div");
    toolbar.id = toolbarId;
    toolbar.hidden = true;
    toolbar.innerHTML = '<span data-codey-count>已选 0 轮</span><button type="button" data-codey-delete data-danger>删除</button><button type="button" data-codey-clear>取消</button>';
    toolbar.querySelector("[data-codey-delete]")?.addEventListener("click", () => void deleteSelected());
    toolbar.querySelector("[data-codey-clear]")?.addEventListener("click", () => {
      clearLogicalMessageSelections(getSessionId());
      selectedRows().forEach((row) => {
        setLogicalRowSelected(row, false);
      });
      lastSelectedRow = null;
      syncSelectionGroups();
      updateToolbar();
    });
    document.body.appendChild(toolbar);
  };

  const hasCanonicalTurnAncestor = (row) => {
    let parent = row.parentElement;
    while (parent) {
      if (parent.matches?.(conversationTurnSelector)) return true;
      parent = parent.parentElement;
    }
    return false;
  };

  const isTopLevelConversationTurn = (row) => (
    row instanceof HTMLElement
    && row.matches?.(conversationTurnSelector)
    && !hasCanonicalTurnAncestor(row)
    && isRenderedSessionElement(row)
  );

  const messageSelectionRowsWithin = (root) => {
    // A direct canonical boundary is the common streaming path. Keep this fast
    // path, and only select top-level canonical [data-turn-key] turn rows.
    if (root instanceof HTMLElement && root.matches?.(conversationTurnSelector)) {
      return isTopLevelConversationTurn(root) ? [root] : [];
    }
    if (typeof root?.querySelectorAll !== "function") return [];
    return [...root.querySelectorAll(conversationTurnSelector)].filter(isTopLevelConversationTurn);
  };

  const messageSelectionRecord = (row) => {
    if (!(row instanceof HTMLElement)) return null;
    const messageId = getMessageId(row);
    if (!messageId) return null;
    const metadata = messageTurnMetadata(row, messageId);
    return {
      messageId,
      metadata,
      row,
      signature: JSON.stringify([
        messageId,
        metadata.status,
        metadata.hasUserMessage,
      ]),
    };
  };

  const groupMessageSelectionRecords = (records, sessionId) => {
    const mergeMessageIds = (...groups) => [...new Set(
      groups.flat().map(normalizeMessageId).filter(Boolean),
    )];
    const cachedGroupObservations = new Map();
    records.forEach((record, recordIndex) => {
      if (!record) return;
      const cachedIds = knownLogicalMessageIds(sessionId, record.messageId);
      if (cachedIds.length < 2) return;
      const cacheKey = hardDeletedMessageKey(sessionId, cachedIds[0]);
      const observation = cachedGroupObservations.get(cacheKey) || {
        cachedIds,
        members: [],
      };
      observation.members.push({
        cachedIndex: cachedIds.indexOf(record.messageId),
        recordIndex,
      });
      cachedGroupObservations.set(cacheKey, observation);
    });
    cachedGroupObservations.forEach(({ cachedIds, members }) => {
      const topologyChanged = members.some((member, index) => {
        const next = members[index + 1];
        return next && (
          next.recordIndex !== member.recordIndex + 1
          || next.cachedIndex <= member.cachedIndex
        );
      });
      if (topologyChanged) invalidateLogicalMessageGroup(sessionId, cachedIds);
    });

    records.filter(Boolean).forEach((record) => {
      const cachedIds = knownLogicalMessageIds(sessionId, record.messageId);
      const cachedIndex = cachedIds.indexOf(record.messageId);
      if (cachedIndex < 0) return;
      if (record.metadata.hasUserMessage === true && cachedIndex > 0) {
        invalidateLogicalMessageGroup(sessionId, cachedIds);
      }
    });

    const groups = [];
    let previousGroup = null;
    let previousRecord = null;
    records.forEach((record) => {
      if (!record) {
        previousGroup = null;
        previousRecord = null;
        return;
      }
      const cachedIds = knownLogicalMessageIds(sessionId, record.messageId);
      const previousRecordClosesGroup = (
        previousGroup?.messageIds[previousGroup.messageIds.length - 1]
        === previousRecord?.messageId
      );
      const cachedWithPrevious = (
        cachedIds.length > 1
        && Boolean(previousRecord)
        && cachedIds.includes(previousRecord.messageId)
      );
      const heuristicallyContinuesInterruptedRequest = (
        previousRecordClosesGroup
        && record.metadata.hasUserMessage === false
        && previousRecord?.metadata.status === "interrupted"
        && previousGroup?.originHasUserMessage === true
      );
      if (
        previousGroup
        && (cachedWithPrevious || heuristicallyContinuesInterruptedRequest)
      ) {
        previousGroup.records.push(record);
        previousGroup.messageIds = mergeMessageIds(
          previousGroup.messageIds,
          cachedIds,
          record.messageId,
        );
      } else {
        previousGroup = {
          messageIds: mergeMessageIds(
            cachedIds.length > 1 ? cachedIds : [record.messageId],
          ),
          originHasUserMessage: (
            record.metadata.hasUserMessage === true
            || cachedIds.length > 1
          ),
          records: [record],
        };
        groups.push(previousGroup);
      }
      previousRecord = record;
    });
    groups.forEach((group) => {
      if (group.messageIds.length > 1) {
        group.messageIds = rememberLogicalMessageIds(sessionId, group.messageIds);
      }
    });
    return groups;
  };

  const messageSelectButtonForRow = (row) => {
    const cachedButton = messageSelectButtons.get(row);
    if (
      cachedButton
      && cachedButton.isConnected !== false
      && cachedButton.parentElement === row
    ) return cachedButton;
    return row.querySelector("[data-codey-message-select]");
  };

  const installMessageSelectButton = (row) => {
    const existingButton = messageSelectButtonForRow(row);
    if (existingButton) {
      messageSelectButtons.set(row, existingButton);
      return { button: existingButton, installed: false };
    }
    const button = document.createElement("button");
    button.type = "button";
    button.dataset.codeyMessageSelect = "true";
    button.setAttribute("aria-pressed", row.classList.contains(selectedClass) ? "true" : "false");
    button.setAttribute("aria-label", "选择这一轮对话");
    button.title = "选择这一轮对话；按住 Shift 可连续选择";
    button.textContent = row.classList.contains(selectedClass) ? "✓" : "○";
    button.addEventListener("click", (event) => {
      event.preventDefault();
      event.stopPropagation();
      selectRow(row, event);
    });
    // 行的定位交给零特异性的 :where 规则：默认 static 的行得到 relative，
    // Codex 自己定位过的行不受影响；避免在安装循环里读取布局。
    row.dataset.codeyMessageRow = "true";
    row.appendChild(button);
    messageSelectButtons.set(row, button);
    return { button, installed: true };
  };

  const adjacentMessageSelectionRows = (root) => {
    if (!(root instanceof HTMLElement)) return [];
    const nearestRows = (elements) => {
      const rows = [];
      for (const element of elements) {
        rows.push(...messageSelectionRowsWithin(element));
      }
      return rows.filter((row, index) => (
        isRenderedSessionElement(row)
        && rows.indexOf(row) === index
        && !hasCanonicalTurnAncestor(row)
      ));
    };
    let current = root;
    for (let level = 0; level < 4 && current; level += 1) {
      const precedingSiblings = [];
      const followingSiblings = [];
      let sibling = current.previousElementSibling;
      while (sibling && precedingSiblings.length < maxAdjacentMessageSelectionRows) {
        precedingSiblings.push(sibling);
        sibling = sibling.previousElementSibling;
      }
      sibling = current.nextElementSibling;
      while (sibling && followingSiblings.length < maxAdjacentMessageSelectionRows) {
        followingSiblings.push(sibling);
        sibling = sibling.nextElementSibling;
      }
      const preceding = nearestRows(precedingSiblings).at(-1);
      const following = nearestRows(followingSiblings)[0];
      if (preceding || following) {
        // Keep a short run of nearby turns. This covers virtualized wrappers
        // and logical continuations without returning to a full-page scan.
        // The sibling walks above already hold that run, so reuse them
        // instead of materialising the parent's live HTMLCollection.
        const nearby = [...precedingSiblings].reverse().concat(current, followingSiblings);
        const nearbyRows = nearestRows(nearby);
        return [...new Set([preceding, ...nearbyRows, root, following].filter(Boolean))];
      }
      current = current.parentElement;
    }
    return [root];
  };

  const installMessageSelection = (root = document) => {
    mountToolbar();
    if (lastSelectedRow?.isConnected === false) lastSelectedRow = null;
    let rows = messageSelectionRowsWithin(root);
    if (!rows.length) {
      // 侧栏等局部区域没有轮次，不能据此判断会话已切换。
      if (root === document || root === document.body || root === document.documentElement) {
        updateToolbar({ includeRows: false });
      }
      return;
    }
    let installed = false;
    const directCanonicalRow = rows.length === 1 && rows[0] === root;
    let sessionId = "";
    if (directCanonicalRow) {
      const record = messageSelectionRecord(root);
      const cachedButton = messageSelectButtons.get(root);
      const cachedButtonMounted = (
        cachedButton
        && cachedButton.isConnected !== false
        && cachedButton.parentElement === root
      );
      const previousLogicalAnchor = logicalAnchorForMessageRow(root);
      const logicalTopologyChanged = (
        previousLogicalAnchor !== root
        && previousLogicalAnchor.isConnected === false
      );
      sessionId = hardDeletedMessageKeys.size ? getSessionId() : "";
      if (record && isHardDeletedMessage(sessionId, record.messageId)) {
        root.remove();
        syncSelectionGroups();
        updateToolbar();
        return;
      }
      if (
        record
        && cachedButtonMounted
        && root.dataset.codeySelectionSignature === record.signature
        && !logicalTopologyChanged
      ) return;
      // A new, hydrated, completed, or virtualized physical row can change its
      // relationship with the immediately preceding turn. Recompute the
      // mounted conversation once for those bounded transitions; stable
      // streaming scans retain the direct-row fast path above.
      const adjacentRows = adjacentMessageSelectionRows(root);
      if (adjacentRows.includes(root)) rows = adjacentRows;
    }
    // Stable scans return through the direct-row signature fast path above.
    // Resolve the session only for rows whose identity or logical grouping may
    // have changed, so the virtualization cache stays scoped to one task.
    if (!sessionId) sessionId = getSessionId();
    const records = rows.map((row) => {
      const record = messageSelectionRecord(row);
      if (!record) return null;
      if (isHardDeletedMessage(sessionId, record.messageId)) {
        row.remove();
        installed = true;
        return null;
      }
      const previousMessageId = row.dataset.codeyMessageId || "";
      if (previousMessageId !== record.messageId) {
        const previousNormalizedMessageId = normalizeMessageId(previousMessageId);
        if (
          previousNormalizedMessageId
          && previousNormalizedMessageId !== record.messageId
        ) {
          const previousAnchor = logicalAnchorForMessageRow(row);
          if (previousAnchor === row) {
            setLogicalRowSelected(previousAnchor, false);
            if (lastSelectedRow === previousAnchor) lastSelectedRow = null;
          } else {
            row.classList.remove(selectedClass);
            updateSelectionButton(previousAnchor);
            if (lastSelectedRow === row) lastSelectedRow = previousAnchor;
          }
        }
        row.dataset.codeyMessageId = record.messageId;
        installed = true;
      }
      row.dataset.codeyMessageRow = "true";
      const buttonResult = installMessageSelectButton(row);
      record.button = buttonResult.button;
      installed = installed || buttonResult.installed;
      return record;
    });

    groupMessageSelectionRecords(records, sessionId).forEach((group) => {
      const anchor = group.records[0].row;
      const groupedRows = group.records.map((record) => record.row);
      const groupedMessageIds = group.messageIds;
      const groupSelected = (
        logicalMessageGroupIsSelected(sessionId, groupedMessageIds)
        || groupedRows.some((row) => (
          row.classList.contains(selectedClass)
          && row.dataset.codeyLogicalTurn !== "continuation"
        ))
      );
      if (groupSelected) {
        rememberLogicalMessageSelection(sessionId, groupedMessageIds, true);
      }
      messageLogicalRowsByAnchor.set(anchor, groupedRows);
      group.records.forEach((record, index) => {
        const { button, row } = record;
        const logicalTurn = index === 0 ? "anchor" : "continuation";
        if (row.dataset.codeyLogicalTurn !== logicalTurn) installed = true;
        messageLogicalAnchorByRow.set(row, anchor);
        row.dataset.codeyLogicalTurn = logicalTurn;
        row.dataset.codeySelectionSignature = record.signature;
        if (groupSelected) row.classList.add(selectedClass);
        else row.classList.remove(selectedClass);
        button.hidden = index !== 0;
        button.tabIndex = index === 0 ? 0 : -1;
        if (index === 0) button.removeAttribute("aria-hidden");
        else button.setAttribute("aria-hidden", "true");
        if (lastSelectedRow === row && index !== 0) lastSelectedRow = anchor;
        if (index === 0) row.dataset.codeyMessageIds = JSON.stringify(groupedMessageIds);
        else delete row.dataset.codeyMessageIds;
      });
      updateSelectionButton(anchor);
    });
    if (installed || records.some(Boolean)) {
      syncSelectionGroups();
      updateToolbar();
    }
  };

  const scan = (root = document, syncTitles = true) => {
    // Streaming output makes conversation turns by far the most frequent scan
    // root. Sidebar controls can never live inside a turn, so running their
    // installers there is a guaranteed-miss walk of the whole turn subtree.
    if (root instanceof HTMLElement) {
      const sidebarRoot = root.matches(sidebarScanRootSelector);
      const directConversationRoot = !sidebarRoot && root.matches(conversationTurnSelector);
      const conversationOnlyWrapper = (
        !sidebarRoot && !directConversationRoot
        && !root.querySelector?.(sidebarScanRootSelector)
        && Boolean(root.querySelector?.(conversationTurnSelector))
      );
      if (directConversationRoot || conversationOnlyWrapper) {
        installMessageSelection(root);
        return;
      }
    }
    installProjectImportButtons(root);
    installSessionExportButtons(root);
    installTasksImportButton(root);
    installSessionDeleteButtons(root);
    installThreadUpdatedTimes(root);
    recoverHiddenRunningThreads(root);
    installMessageSelection(root);
    syncSidebarClassObserver(root);
    if (syncTitles) syncSidebarTitles(root);
  };

  window.__codeyBridge = callBridge;
  window.__codeyGetSessionId = getSessionId;
  window.__codeyGetSessionTitle = getSessionTitle;
  window.__codeySyncSidebarTitles = syncSidebarTitles;
  window.__codeyGetMessageId = getMessageId;
  window.__codeyReconcileStaleCompletedTask = reconcileStaleCompletedTask;
  window.__codeyProjectPathFromRow = projectPathFromRow;
  window.__codeyFormatRelativeThreadTime = formatRelativeThreadTime;
  window.__codeyThreadTimestampMsFromPayload = threadTimestampMsFromPayload;
  window.__codeyUpdateThreadUpdatedAt = updateThreadUpdatedAt;
  window.__codeyInstallThreadUpdatedTimes = installThreadUpdatedTimes;
  window.__codeyHasNativeThreadStatus = hasNativeThreadStatus;
  window.__codeyUpdateThreadRunningPriority = updateThreadRunningPriority;
  window.__codeyRecoverHiddenRunningThreads = recoverHiddenRunningThreads;
  window.__codeyRefreshRecentLocalSessions = refreshRecentLocalSessions;
  window.__codeyExportSession = exportSession;
  window.__codeyImportSessionFile = importSessionFile;
  window.__codeyInstallSessionDeleteButtons = installSessionDeleteButtons;
  window.__codeySyncSelectionGroups = syncSelectionGroups;
  window.__codeyDeleteSelectedMessages = deleteSelected;
  window.__codeyInstallMessageSelection = installMessageSelection;

  const codeyOwnedSelector = [
    rendererSettingsButtonSelector,
    `#${toolbarId}`,
    `#${toastId}`,
    `#${sidebarActionTooltipId}`,
    `[${sessionExportAttribute}]`,
    `[${tasksImportAttribute}]`,
    `[${batchExportAttribute}]`,
    "#codey-batch-export",
    `[${projectImportAttribute}]`,
    `[${sessionDeleteAttribute}]`,
    `[${threadUpdatedAtAttribute}]`,
    "[data-codey-message-select]",
    "[data-codey-prompt-optimize]",
  ].join(", ");
  const scanBoundarySelector = [
    sidebarScanRootSelector,
    conversationTurnSelector,
  ].join(", ");
  const interactiveControlSelector = [
    "button",
    "[role=button]",
    "[role=menuitem]",
    "[role=option]",
    "[role=switch]",
    "input",
    "label",
  ].join(", ");
  const relevantAddedSelector = [
    scanBoundarySelector,
    interactiveControlSelector,
  ].join(", ");
  const addedWithSessionSelector = `${relevantAddedSelector}, ${sessionIdentitySelector}`;
  const removedWithSessionSelector = `${conversationTurnSelector}, ${sessionIdentitySelector}`;
  const pendingScanRoots = new Set();
  let pendingScanRootsByNode = new WeakMap();
  const pendingScanRootsByIdentity = new Map();
  let pendingMessageSelectionScan = null;
  const queueToolbarSync = () => {
    if (selectedLogicalMessageIdsByKey.size || document.getElementById(toolbarId)?.hidden === false) {
      pendingMessageSelectionScan ??= "toolbar";
    }
  };
  const pendingScanCount = () => pendingScanRoots.size + (pendingMessageSelectionScan ? 1 : 0);
  const deferredMutationBatches = [];
  const deferredMutationSourceQueue = [];
  const deferredMutationInputQueue = [];
  const deferredMutationIdentityIndex = new Map();
  let deferredMutationSequence = 0;
  const deferredMutationSequences = new WeakMap();
  let deferredMutationTaskCount = 0;
  let deferredMutationNodeCount = 0;
  let deferredMutationInputRecordCount = 0;
  let deferredMutationInputNodeCount = 0;
  let deferredMutationFlushScheduled = false;
  let deferredMutationFlushHandle = 0;
  let deferredMutationFlushUsesAnimationFrame = false;
  const deferredMutationTaskSet = new WeakSet();
  const nowMs = () => (
    typeof globalThis.performance === "object"
      && typeof globalThis.performance?.now === "function"
      ? globalThis.performance.now()
      : Date.now()
  );
  // 每个回调只更新一份计数。分批处理时，原始变更和节点不重复计入。
  const sessionStats = (window.__codeyObserverStats ||= {})["codey-inject.sessionToolMutations"] ??= {
    calls: 0, items: 0, totalMs: 0, maxMs: 0,
    mutations: 0, nodes: 0, processedNodes: 0, scannedRoots: 0,
    pending: 0, pendingNodes: 0, skipped: 0,
    timing: { handleMs: 0, flushMs: 0, scanMs: 0 },
  };
  const updateSessionMutationPending = () => {
    sessionStats.pending = deferredMutationTaskCount + deferredMutationInputRecordCount + pendingScanCount();
    sessionStats.pendingNodes = deferredMutationNodeCount + deferredMutationInputNodeCount;
  };
  const finishMutationBatch = (startedAt, count, deferred) => {
    const elapsed = nowMs() - startedAt;
    sessionStats.calls += 1;
    sessionStats.items += count;
    sessionStats.totalMs += elapsed;
    sessionStats.maxMs = Math.max(sessionStats.maxMs, elapsed);
    sessionStats.timing[deferred ? "flushMs" : "handleMs"] += elapsed;
    updateSessionMutationPending();
    if (!deferred) scheduleDeferredMutationFlush();
  };

  const isCodeyOwned = (element) => (
    element instanceof HTMLElement
    && (
      element.matches?.(codeyOwnedSelector)
      || element.closest?.(codeyOwnedSelector)
    )
  );
  const containsRelevantElement = (
    element,
    relevance = new WeakMap(),
    selector = relevantAddedSelector,
  ) => {
    if (!(element instanceof HTMLElement)) return false;
    const cached = relevance.get(element);
    if (cached?.has(selector)) return cached.get(selector);
    // One containment query per candidate subtree. Scoping the cache by
    // selector keeps interactive-only additions separate from removed turns.
    const relevantDescendant = element.querySelector?.(selector);
    const found = Boolean(element.matches?.(selector) || relevantDescendant);
    let current = relevantDescendant || element;
    while (current) {
      let currentResults = relevance.get(current);
      if (!currentResults) {
        currentResults = new Map();
        relevance.set(current, currentResults);
      }
      currentResults.set(selector, true);
      if (current === element) break;
      current = current.parentElement;
    }
    if (!relevantDescendant) {
      const currentResults = relevance.get(element) || new Map();
      currentResults.set(selector, false);
      relevance.set(element, currentResults);
    }
    return found;
  };
  const nearestScanRoot = (element) => {
    if (!(element instanceof HTMLElement)) return null;
    return element.closest?.(scanBoundarySelector)
      || element.querySelector?.(scanBoundarySelector)
      || null;
  };
  const addedSubtreeScanRoot = (element) => {
    if (!(element instanceof HTMLElement)) return null;
    const enclosingBoundary = element.closest?.(scanBoundarySelector);
    if (enclosingBoundary) return enclosingBoundary;
    // Keep the whole newly-added wrapper when it contains several sibling
    // boundaries. nearestScanRoot() intentionally returns only one node and is
    // still appropriate for attribute/removal mutations.
    return element.querySelector?.(scanBoundarySelector) ? element : null;
  };
  const threadClassMutationMayAffectStatus = (target, threadRow, oldClassName) => (
    target === threadRow
    || nativeThreadStatusClassPattern.test(String(oldClassName || ""))
    || nativeThreadStatusClassPattern.test(String(target?.className || ""))
  );
  const scanRootPriority = (root) => {
    if (root === document.documentElement || root === document.body) return 4;
    if (root.matches?.("header, nav, [data-app-action-sidebar-section]")) return 3;
    if (root.matches?.(sidebarThreadRowSelector)) return 2;
    if (root.matches?.(conversationTurnSelector)) return 0;
    return 1;
  };
  const scanRootIdentity = (root) => {
    const turnKey = root.getAttribute?.("data-turn-key");
    if (turnKey) return `turn:${turnKey}`;
    const threadId = root.getAttribute?.("data-app-action-sidebar-thread-id");
    if (threadId) return `thread:${threadId}`;
    const projectId = root.getAttribute?.("data-app-action-sidebar-project-id");
    if (projectId) return `project:${projectId}`;
    return "";
  };
  const removePendingScanRoot = (root) => {
    if (!pendingScanRoots.delete(root)) return;
    const metadata = pendingScanRootsByNode.get(root);
    const identity = metadata?.identity;
    if (identity && pendingScanRootsByIdentity.get(identity) === root) {
      pendingScanRootsByIdentity.delete(identity);
    }
  };
  const addPendingScanRoot = (root) => {
    if (!(root instanceof HTMLElement)) return false;
    // Header mounts must stay fresh even while the root budget is saturated,
    // otherwise the settings button can go stale for a whole mutation storm.
    if (
      root.matches?.("header, nav, [data-sidebar-navigation-root]")
      || root.querySelector?.("nav, [data-sidebar-navigation-root]")
    ) {
      window.__codeyRendererInvalidateHeaderMount?.(root);
    }
    // Unknown/new Codex DOM shapes must degrade by skipping optional controls,
    // not by turning a burst of virtualized rows into a synchronous full-page
    // scan on the renderer thread.
    if (pendingScanRoots.has(root)) return false;
    const identity = scanRootIdentity(root);
    const sameIdentityRoot = identity
      ? pendingScanRootsByIdentity.get(identity)
      : null;
    if (sameIdentityRoot && sameIdentityRoot !== root) {
      removePendingScanRoot(sameIdentityRoot);
      pendingScanRoots.add(root);
      pendingScanRootsByNode.set(root, { identity });
      pendingScanRootsByIdentity.set(identity, root);
      updateSessionMutationPending();
      return true;
    }
    if (pendingScanRoots.size >= maxPendingScanRoots) {
      // A later mutation for the same priority replaces stale work so the
      // newest identity, topology or interaction change is retained.
      const staleRoot = [...pendingScanRoots]
        .sort((left, right) => scanRootPriority(left) - scanRootPriority(right))[0];
      if (!staleRoot || scanRootPriority(staleRoot) > scanRootPriority(root)) return false;
      removePendingScanRoot(staleRoot);
    }
    for (const pendingRoot of pendingScanRoots) {
      if (pendingRoot === root || pendingRoot.contains?.(root)) return false;
      if (root.contains?.(pendingRoot)) removePendingScanRoot(pendingRoot);
    }
    pendingScanRoots.add(root);
    pendingScanRootsByNode.set(root, { identity });
    if (identity) pendingScanRootsByIdentity.set(identity, root);
    updateSessionMutationPending();
    return true;
  };
  const flushIncrementalScans = () => {
    if (disposed) return;
    scanTimer = 0;
    scanDeadline = 0;
    // addPendingScanRoot() maintains a nested-free queue, so the flush must
    // not repeat the same containment checks over every pending root.
    const roots = [...pendingScanRoots].filter((root) => root.isConnected !== false);
    const selectionScan = pendingMessageSelectionScan;
    pendingScanRoots.clear();
    pendingScanRootsByIdentity.clear();
    pendingMessageSelectionScan = null;
    updateSessionMutationPending();
    const startedAt = nowMs();
    let scannedRoots = 0;
    if (
      selectionScan
      && !roots.includes(document.body)
      && !roots.includes(document.documentElement)
    ) {
      if (selectionScan === "toolbar") updateToolbar({ includeRows: false });
      else installMessageSelection(document);
      scannedRoots += 1;
    }
    for (let index = 0; index < roots.length; index += 1) {
      const root = roots[index];
      if (scannedRoots > 0) {
        const elapsed = nowMs() - startedAt;
        if (
          elapsed >= maxIncrementalScanDurationMs
          || scannedRoots >= maxIncrementalScanRootsPerFlush
        ) {
          roots.slice(index).forEach(addPendingScanRoot);
          break;
        }
      }
      scan(root, true);
      scannedRoots += 1;
    }
    sessionStats.scannedRoots += scannedRoots;
    sessionStats.timing.scanMs += nowMs() - startedAt;
    if (pendingScanCount()) scheduleIncrementalScan(null);
  };
  const scheduleIncrementalScan = (root) => {
    if (disposed) return;
    if (root === null) {
      // A flush already left its overflow roots in the queue. Do not let the
      // root-only scheduling entry point consume the budget a second time.
      if (!pendingScanCount()) return;
    } else {
      addPendingScanRoot(root);
    }
    const now = Date.now();
    if (!scanDeadline) scanDeadline = now + maxScanLatencyMs;
    // The debounce restarts on every batch, so a sustained mutation stream
    // could otherwise defer the flush indefinitely while roots pile up.
    const delay = Math.max(0, Math.min(scanDebounceMs, scanDeadline - now));
    window.clearTimeout(scanTimer);
    scanTimer = window.setTimeout(flushIncrementalScans, delay);
  };
  const scheduleInitialScan = () => {
    const run = () => {
      initialScanHandle = 0;
      if (disposed) return;
      try {
        scan();
      } catch (error) {
        window.__codeySessionToolsError = error instanceof Error
          ? `${error.name}: ${error.message}`
          : String(error);
        console.error("[Codey] deferred session tools scan failed", error);
      }
    };
    if (typeof window.requestIdleCallback === "function") {
      // Do not force this optional full-page discovery through a timeout: on a
      // continuously scrolling/animating renderer that would move the same
      // synchronous work back onto a latency-sensitive frame.
      initialScanUsesIdleCallback = true;
      initialScanHandle = window.requestIdleCallback(run);
    } else {
      initialScanHandle = window.setTimeout(run, 0);
    }
  };

  const mutationNodeCount = (mutation) => (
    (mutation.addedNodes?.length || 0) + (mutation.removedNodes?.length || 0)
  );
  const mutationSequenceFor = (mutation) => {
    if (!mutation || typeof mutation !== "object") return ++deferredMutationSequence;
    let sequence = deferredMutationSequences.get(mutation);
    if (sequence === undefined) {
      sequence = ++deferredMutationSequence;
      deferredMutationSequences.set(mutation, sequence);
    }
    return sequence;
  };
  const mutationHasBoundaryNode = (nodes, selector, probeBudget) => {
    const length = nodes?.length || 0;
    for (let index = 0; index < length; index += 1) {
      if (probeBudget.remaining <= 0) return false;
      const node = nodes[index];
      if (!(node instanceof HTMLElement)) continue;
      probeBudget.remaining -= 1;
      if (node.matches?.(selector) || node.querySelector?.(selector)) return true;
    }
    return false;
  };
  const isCriticalMutation = (mutation, probeBudget) => (
    mutation.type === "childList"
    && (
      mutationHasBoundaryNode(
        mutation.addedNodes,
        scanBoundarySelector,
        probeBudget,
      )
      || mutationHasBoundaryNode(
        mutation.removedNodes,
        conversationTurnSelector,
        probeBudget,
      )
    )
  );
  const mutationTaskNodeCount = (task) => {
    const addedStart = Number(task.addedOffset) || 0;
    const removedStart = Number(task.removedOffset) || 0;
    return Math.max(0, (task.addedNodes?.length || 0) - addedStart)
      + Math.max(0, (task.removedNodes?.length || 0) - removedStart);
  };
  const arraySlice = (values, start, end) => (
    Array.prototype.slice.call(values || [], start, end)
  );
  const sliceMutationTask = (task, nodeLimit) => {
    const addedOffset = Number(task.addedOffset) || 0;
    const removedOffset = Number(task.removedOffset) || 0;
    const addedCount = Math.min(
      Math.max(0, (task.addedNodes?.length || 0) - addedOffset),
      nodeLimit,
    );
    const removedCount = Math.min(
      Math.max(0, (task.removedNodes?.length || 0) - removedOffset),
      nodeLimit - addedCount,
    );
    const batchAddedNodes = arraySlice(
      task.addedNodes,
      addedOffset,
      addedOffset + addedCount,
    );
    const batchRemovedNodes = arraySlice(
      task.removedNodes,
      removedOffset,
      removedOffset + removedCount,
    );
    const nextAddedOffset = addedOffset + addedCount;
    const nextRemovedOffset = removedOffset + removedCount;
    return {
      batch: {
        sequence: task.sequence,
        critical: task.critical,
        deferredIdentity: task.deferredIdentity,
        addedNodes: batchAddedNodes,
        removedNodes: batchRemovedNodes,
        mutation: {
          type: "childList",
          target: task.mutation.target,
          addedNodes: batchAddedNodes,
          removedNodes: batchRemovedNodes,
        },
      },
      tail: mutationTaskNodeCount({
        ...task,
        addedOffset: nextAddedOffset,
        removedOffset: nextRemovedOffset,
      }) > 0 ? {
        ...task,
        addedOffset: nextAddedOffset,
        removedOffset: nextRemovedOffset,
      } : null,
    };
  };
  const mutationBatchNodeCount = (batch) => batch
    .reduce((count, task) => count + mutationTaskNodeCount(task), 0);
  const deferredMutationTaskIdentity = (task) => {
    if (task.deferredIdentity !== undefined) return task.deferredIdentity;
    const boundaryIdentity = scanRootIdentity(task.mutation?.target);
    if (boundaryIdentity) {
      task.deferredIdentity = boundaryIdentity;
      return boundaryIdentity;
    }
    let nodeIdentity = "";
    const addedStart = Number(task.addedOffset) || 0;
    const removedStart = Number(task.removedOffset) || 0;
    const addedEnd = Math.min(task.addedNodes?.length || 0, addedStart + 16);
    const removedEnd = Math.min(task.removedNodes?.length || 0, removedStart + 16);
    for (let index = addedStart; index < addedEnd && !nodeIdentity; index += 1) {
      const node = task.addedNodes[index];
      if (node instanceof HTMLElement) nodeIdentity = scanRootIdentity(node);
    }
    for (let index = removedStart; index < removedEnd && !nodeIdentity; index += 1) {
      const node = task.removedNodes[index];
      if (node instanceof HTMLElement) nodeIdentity = scanRootIdentity(node);
    }
    task.deferredIdentity = nodeIdentity || "";
    return task.deferredIdentity;
  };
  const deferredMutationEntryIdentity = (task) => {
    if (!deferredMutationTaskSet.has(task)) return task.deferredIdentity || "";
    const identity = deferredMutationTaskIdentity(task);
    if (identity) task.deferredIdentity = identity;
    return identity;
  };
  const deferredMutationTaskGroups = () => (
    deferredMutationBatches.length || !deferredMutationSourceQueue.length
      ? [...deferredMutationBatches, deferredMutationSourceQueue]
      : [deferredMutationSourceQueue]
  );
  const forEachDeferredMutationTask = (callback) => {
    for (const batch of deferredMutationTaskGroups()) {
      for (const task of batch) callback(task);
    }
  };
  const rebuildDeferredMutationIdentityIndex = () => {
    deferredMutationIdentityIndex.clear();
    forEachDeferredMutationTask((pending) => {
      const identity = deferredMutationEntryIdentity(pending);
      const indexed = identity ? deferredMutationIdentityIndex.get(identity) : null;
      if (identity && (!indexed || indexed.sequence < pending.sequence)) {
        deferredMutationIdentityIndex.set(identity, pending);
      }
    });
  };
  const oldestDeferredMutationTask = (predicate = () => true) => {
    let selected = null;
    forEachDeferredMutationTask((task) => {
      if (
        predicate(task)
        && (!selected || Number(task.sequence) < Number(selected.sequence))
      ) {
        selected = task;
      }
    });
    return selected;
  };
  const newestDeferredMutationTaskForIdentity = (identity) => {
    let selected = null;
    forEachDeferredMutationTask((task) => {
      if (
        deferredMutationEntryIdentity(task) === identity
        && (!selected || Number(task.sequence) > Number(selected.sequence))
      ) {
        selected = task;
      }
    });
    return selected;
  };
  const removeDeferredMutationTask = (task) => {
    const batch = task?.deferredBatch;
    const taskIndex = batch?.indexOf(task) ?? -1;
    if (taskIndex < 0) return false;
    const identity = deferredMutationEntryIdentity(task);
    batch.splice(taskIndex, 1);
    deferredMutationTaskCount = Math.max(0, deferredMutationTaskCount - 1);
    deferredMutationNodeCount = Math.max(
      0,
      deferredMutationNodeCount - mutationTaskNodeCount(task),
    );
    if (batch !== deferredMutationSourceQueue && !batch.length) {
      const batchIndex = deferredMutationBatches.indexOf(batch);
      if (batchIndex >= 0) deferredMutationBatches.splice(batchIndex, 1);
    }
    task.deferredBatch = null;
    if (identity && deferredMutationIdentityIndex.get(identity) === task) {
      deferredMutationIdentityIndex.delete(identity);
      const replacement = newestDeferredMutationTaskForIdentity(identity);
      if (replacement) deferredMutationIdentityIndex.set(identity, replacement);
    }
    return true;
  };
  const trimDeferredMutationQueue = () => {
    const needsTrim = () => (
      deferredMutationBatches.length > maxDeferredMutationBatches
      || deferredMutationTaskCount > maxDeferredMutationTasks
      || deferredMutationNodeCount > maxDeferredMutationNodes
    );
    if (!needsTrim()) {
      updateSessionMutationPending();
      return;
    }
    // O(Q log Q) 单次排序 + 线性批压缩，替代原先 while 循环内反复全量遍历 O(Q^2) 与逐条 splice。
    const nonCritical = [];
    const supersededCritical = [];
    const newestCritical = [];
    forEachDeferredMutationTask((task) => {
      if (!task.critical) {
        nonCritical.push(task);
      } else if (
        deferredMutationIdentityIndex.get(deferredMutationEntryIdentity(task)) !== task
      ) {
        supersededCritical.push(task);
      } else {
        newestCritical.push(task);
      }
    });
    const byOldest = (a, b) => Number(a.sequence) - Number(b.sequence);
    nonCritical.sort(byOldest);
    supersededCritical.sort(byOldest);
    newestCritical.sort(byOldest);
    const evicted = new Set();
    const batchRemaining = new Map();
    for (const batch of deferredMutationBatches) {
      batchRemaining.set(batch, batch.length);
    }
    let liveBatches = deferredMutationBatches.length;
    const evictList = (list) => {
      for (const task of list) {
        if (!needsTrim() && liveBatches <= maxDeferredMutationBatches) break;
        if (
          liveBatches <= maxDeferredMutationBatches
          && deferredMutationTaskCount <= maxDeferredMutationTasks
          && deferredMutationNodeCount <= maxDeferredMutationNodes
        ) {
          break;
        }
        evicted.add(task);
        deferredMutationTaskCount = Math.max(0, deferredMutationTaskCount - 1);
        deferredMutationNodeCount = Math.max(
          0,
          deferredMutationNodeCount - mutationTaskNodeCount(task),
        );
        const batch = task.deferredBatch;
        if (batch && batchRemaining.has(batch)) {
          const left = batchRemaining.get(batch) - 1;
          batchRemaining.set(batch, left);
          if (left <= 0) liveBatches -= 1;
        }
        task.deferredBatch = null;
      }
    };
    evictList(nonCritical);
    evictList(supersededCritical);
    evictList(newestCritical);
    if (evicted.size > 0) {
      const compactArray = (arr) => {
        let write = 0;
        for (let read = 0; read < arr.length; read += 1) {
          if (!evicted.has(arr[read])) {
            arr[write] = arr[read];
            write += 1;
          }
        }
        arr.length = write;
      };
      compactArray(deferredMutationSourceQueue);
      let writeBatch = 0;
      for (let i = 0; i < deferredMutationBatches.length; i += 1) {
        const batch = deferredMutationBatches[i];
        compactArray(batch);
        if (batch.length > 0) {
          deferredMutationBatches[writeBatch] = batch;
          writeBatch += 1;
        }
      }
      deferredMutationBatches.length = writeBatch;
    }
    rebuildDeferredMutationIdentityIndex();
    updateSessionMutationPending();
  };
  const enqueueMutationBatchTask = (pending, identity) => {
    const lastBatch = deferredMutationBatches.at(-1);
    const pendingNodes = mutationTaskNodeCount(pending);
    if (identity) pending.deferredIdentity = identity;
    deferredMutationTaskSet.add(pending);
    pending.sequence ??= mutationSequenceFor(pending.mutation);
    if (
      lastBatch?.length < maxIncrementalMutationRecordsPerBatch
      && mutationBatchNodeCount(lastBatch) + pendingNodes <= maxIncrementalNodesPerBatch
    ) {
      lastBatch.push(pending);
      pending.deferredBatch = lastBatch;
    } else {
      const nextBatch = [pending];
      pending.deferredBatch = nextBatch;
      deferredMutationBatches.push(nextBatch);
    }
    deferredMutationTaskCount += 1;
    deferredMutationNodeCount += pendingNodes;
    if (identity) deferredMutationIdentityIndex.set(identity, pending);
  };
  const enqueueMutationSourceTask = (task, identity) => {
    const pendingNodes = mutationTaskNodeCount(task);
    if (!pendingNodes) return;
    if (identity) task.deferredIdentity = identity;
    deferredMutationTaskSet.add(task);
    task.sequence ??= mutationSequenceFor(task.mutation);
    task.deferredBatch = deferredMutationSourceQueue;
    deferredMutationSourceQueue.push(task);
    deferredMutationTaskCount += 1;
    deferredMutationNodeCount += pendingNodes;
    if (identity) deferredMutationIdentityIndex.set(identity, task);
  };
  const enqueueMutationTask = (task) => {
    const sourceIdentity = deferredMutationTaskIdentity(task);
    const split = task.mutation.type === "childList"
      ? sliceMutationTask(task, maxIncrementalNodesPerBatch)
      : { batch: task, tail: null };
    if (task.mutation.type !== "childList" || mutationTaskNodeCount(split.batch)) {
      enqueueMutationBatchTask(split.batch, sourceIdentity);
    }
    if (split.tail) enqueueMutationSourceTask(split.tail, sourceIdentity);
    trimDeferredMutationQueue();
    sessionStats.skipped += 1;
  };
  const queueDeferredMutationInputs = (mutations, start) => {
    let records = 0;
    let nodes = 0;
    for (let index = start; index < mutations.length; index += 1) {
      records += 1;
      nodes += mutationNodeCount(mutations[index]);
    }
    if (!records) return 0;
    deferredMutationInputQueue.push({
      mutations,
      offset: start,
      sequence: mutationSequenceFor(mutations[start]),
    });
    deferredMutationInputRecordCount += records;
    deferredMutationInputNodeCount += nodes;
    return nodes;
  };
  const nextDeferredMutationTask = () => {
    let selected = null;
    for (const batch of deferredMutationTaskGroups()) {
      for (const task of batch) {
        if (!selected || Number(task.sequence) < Number(selected.sequence)) {
          selected = task;
        }
      }
    }
    return selected;
  };
  const takeDeferredMutationInput = () => {
    const entry = deferredMutationInputQueue[0];
    if (!entry) return null;
    const end = Math.min(
      entry.mutations.length,
      entry.offset + maxIncrementalMutationRecordsPerBatch,
    );
    const mutations = arraySlice(entry.mutations, entry.offset, end);
    let nodes = 0;
    for (const mutation of mutations) nodes += mutationNodeCount(mutation);
    deferredMutationInputRecordCount = Math.max(
      0,
      deferredMutationInputRecordCount - mutations.length,
    );
    deferredMutationInputNodeCount = Math.max(
      0,
      deferredMutationInputNodeCount - nodes,
    );
    entry.offset = end;
    if (entry.offset >= entry.mutations.length) {
      deferredMutationInputQueue.shift();
    } else {
      entry.sequence = mutationSequenceFor(entry.mutations[entry.offset]);
    }
    return mutations;
  };
  const runDeferredMutationFlush = () => {
    deferredMutationFlushScheduled = false;
    deferredMutationFlushHandle = 0;
    deferredMutationFlushUsesAnimationFrame = false;
    if (disposed) return;
    let mutations = null;
    const nextTask = nextDeferredMutationTask();
    const nextInput = deferredMutationInputQueue[0];
    if (
      nextTask
      && (!nextInput || Number(nextTask.sequence) <= Number(nextInput.sequence))
    ) {
      const identity = deferredMutationEntryIdentity(nextTask);
      removeDeferredMutationTask(nextTask);
      const split = nextTask.mutation.type === "childList"
        ? sliceMutationTask(nextTask, maxIncrementalNodesPerBatch)
        : { batch: nextTask, tail: null };
      if (split.tail) enqueueMutationSourceTask(split.tail, identity);
      mutations = [split.batch.mutation];
    } else {
      mutations = takeDeferredMutationInput();
    }
    if (!mutations?.length) {
      updateSessionMutationPending();
      return;
    }
    rebuildDeferredMutationIdentityIndex();
    updateSessionMutationPending();
    handleSessionToolMutations(mutations, { deferred: true });
    if (
      deferredMutationBatches.length
      || deferredMutationSourceQueue.length
      || deferredMutationInputQueue.length
    ) scheduleDeferredMutationFlush({ yieldToFrame: true });
  };
  const scheduleDeferredMutationFlush = ({ yieldToFrame = false } = {}) => {
    if (
      disposed
      || deferredMutationFlushScheduled
      || (!deferredMutationBatches.length
        && !deferredMutationSourceQueue.length
        && !deferredMutationInputQueue.length)
    ) return;
    deferredMutationFlushScheduled = true;
    if (yieldToFrame && typeof window.requestAnimationFrame === "function") {
      deferredMutationFlushUsesAnimationFrame = true;
      deferredMutationFlushHandle = window.requestAnimationFrame(runDeferredMutationFlush);
    } else if (yieldToFrame || typeof window.queueMicrotask !== "function") {
      deferredMutationFlushUsesAnimationFrame = false;
      deferredMutationFlushHandle = window.setTimeout(runDeferredMutationFlush, 0);
    } else {
      window.queueMicrotask(runDeferredMutationFlush);
    }
  };
  const isTurnInternalChildListMutation = (mutation, cache) => {
    if (mutation?.type !== "childList") return false;
    const target = mutation.target instanceof HTMLElement
      ? mutation.target
      : mutation.target?.parentElement;
    if (!(target instanceof HTMLElement)) return false;
    if (cache.has(target)) return Boolean(cache.get(target));
    const conversationTurn = target.closest?.(conversationTurnSelector) || null;
    cache.set(target, conversationTurn);
    return Boolean(conversationTurn);
  };
  const handleSessionToolMutations = (mutations, { deferred = false } = {}) => {
    if (!mutations?.length) {
      if (!deferred) scheduleDeferredMutationFlush();
      return;
    }
    const startedAt = nowMs();
    const inputCount = mutations.length;
    const turnTargetCache = new WeakMap();
    const relevantMutations = [];
    let totalNodes = 0;
    for (let index = 0; index < inputCount; index += 1) {
      const mutation = mutations[index];
      if (!deferred) totalNodes += mutationNodeCount(mutation);
      // Fast-skip streaming childList churn inside a mounted turn before
      // boundary probing, array slicing, or deferred queue bookkeeping.
      if (isTurnInternalChildListMutation(mutation, turnTargetCache)) continue;
      relevantMutations.push(mutation);
    }
    if (!deferred) {
      sessionStats.mutations += inputCount;
      sessionStats.nodes += totalNodes;
    }
    if (!relevantMutations.length) {
      finishMutationBatch(startedAt, inputCount, deferred);
      return;
    }
    const relevantCount = relevantMutations.length;
    const handleCount = Math.min(relevantCount, maxIncrementalMutationRecordsPerBatch);
    const currentMutations = handleCount < relevantCount
      ? arraySlice(relevantMutations, 0, handleCount)
      : relevantMutations;
    // Sequence the records that run now before assigning a sequence to the
    // overflow entry. Otherwise later overflow work can jump ahead of an
    // earlier record whose large node list needs a deferred tail.
    for (const mutation of currentMutations) mutationSequenceFor(mutation);
    if (handleCount < relevantCount) {
      queueDeferredMutationInputs(relevantMutations, handleCount);
    }
    const taskCount = currentMutations.length;
    try {
      const accepted = [];
      const deferredTasks = [];
      const probeBudget = { remaining: maxCriticalMutationProbeNodes };
      let acceptedNodes = 0;
      let deferRemainingTasks = false;
      const tasks = currentMutations.map((mutation) => {
        const sequence = mutationSequenceFor(mutation);
        if (mutation.type !== "childList") {
          return {
            mutation,
            sequence,
            critical: false,
            addedNodes: [],
            removedNodes: [],
          };
        }
        return {
          mutation,
          sequence,
          critical: isCriticalMutation(mutation, probeBudget),
          addedNodes: mutation.addedNodes || [],
          removedNodes: mutation.removedNodes || [],
        };
      });
      for (const task of tasks) {
        // Once one record needs a deferred tail, queue every later record too.
        // This preserves MutationRecord order while still allowing the first
        // record to use the current batch budget.
        if (deferRemainingTasks) {
          deferredTasks.push(task);
          continue;
        }
        const taskNodes = mutationTaskNodeCount(task);
        const nodeCapacity = Math.max(0, maxIncrementalNodesPerBatch - acceptedNodes);
        if (task.mutation.type !== "childList") {
          accepted.push(task);
        } else if (taskNodes <= nodeCapacity) {
          const { batch } = sliceMutationTask(task, nodeCapacity);
          accepted.push(batch);
          acceptedNodes += mutationTaskNodeCount(batch);
        } else if (nodeCapacity > 0 && taskNodes > 0) {
          const { batch, tail } = sliceMutationTask(task, nodeCapacity);
          accepted.push(batch);
          acceptedNodes += mutationTaskNodeCount(batch);
          deferRemainingTasks = true;
          if (tail) deferredTasks.push(tail);
        } else {
          deferRemainingTasks = true;
          deferredTasks.push(task);
        }
      }
      for (const task of deferredTasks) enqueueMutationTask(task);
      sessionStats.processedNodes += handleSessionToolMutationsImpl(
        accepted.map((task) => task.mutation),
        turnTargetCache,
      );
    } finally {
      finishMutationBatch(startedAt, taskCount, deferred);
    }
  };
  const handleSessionToolMutationsImpl = (mutations, turnTargetCache = null) => {
    if (disposed) return 0;
    let processedNodes = 0;
    let sawNonTurnMutation = false;
    const removalTargets = new Set();
    const hasSelection = selectedLogicalMessageIdsByKey.size > 0;
    const addedSelector = hasSelection ? addedWithSessionSelector : relevantAddedSelector;
    const removedSelector = hasSelection ? removedWithSessionSelector : conversationTurnSelector;
    const relevanceCache = new WeakMap();
    const removalRelevanceCache = new WeakMap();
    const targetContextCache = new WeakMap();
    const contextForTarget = (target) => {
      if (!(target instanceof HTMLElement)) {
        return { conversationTurn: null, threadRow: null };
      }
      const cached = targetContextCache.get(target);
      if (cached) return cached;
      const conversationTurn = turnTargetCache?.has(target)
        ? turnTargetCache.get(target)
        : (target.closest?.(conversationTurnSelector) || null);
      const context = {
        conversationTurn,
        threadRow: target.closest?.(sidebarThreadRowSelector) || null,
      };
      targetContextCache.set(target, context);
      return context;
    };
    for (const mutation of mutations) {
      const target = mutation.target instanceof HTMLElement
        ? mutation.target
        : mutation.target?.parentElement;
      if (mutation.type === "attributes") {
        if (target && !isCodeyOwned(target)) {
          sawNonTurnMutation = true;
          const { threadRow } = contextForTarget(target);
          const relevantThreadClassChange = threadRow
            && mutation.attributeName === "class"
            && threadClassMutationMayAffectStatus(target, threadRow, mutation.oldValue);
          const pureUiAttributeChange = [
            "aria-label",
            "aria-hidden",
            "disabled",
            "hidden",
          ].includes(mutation.attributeName);
          if (relevantThreadClassChange || (
            mutation.attributeName !== "class"
            && !pureUiAttributeChange
          )) {
            const topologyRoot = threadRow || nearestScanRoot(target);
            if (addPendingScanRoot(topologyRoot)) {
              processedNodes += 1;
            }
            const identityChanged = sessionIdentityAttributes.includes(mutation.attributeName);
            if (!topologyRoot && identityChanged && pendingMessageSelectionScan !== "rows") {
              pendingMessageSelectionScan = "rows";
              updateSessionMutationPending();
              processedNodes += 1;
            } else if (identityChanged || mutation.attributeName === "data-app-action-sidebar-thread-active") {
              queueToolbarSync();
            }
          }
        }
        continue;
      }
      const targetContext = contextForTarget(target);
      // Mutation storms inside one mounted turn do not need sidebar or toolbar
      // discovery. Rejecting the whole record before inspecting every added or
      // removed node keeps streaming churn off the optional tool path.
      if (targetContext.conversationTurn) continue;
      sawNonTurnMutation = true;
      // Depends only on mutation.target, so it is identical for every node in
      // this record; streaming appends many text nodes per record.
      let interactiveRoot;
      const interactiveRootFor = () => {
        if (interactiveRoot === undefined) {
          interactiveRoot = target?.closest?.(interactiveControlSelector) || null;
        }
        return interactiveRoot;
      };
      for (const node of mutation.addedNodes || []) {
        const element = node instanceof HTMLElement ? node : null;
        if (!element) {
          if (node?.nodeType !== Node.TEXT_NODE) continue;
          const root = interactiveRootFor();
          if (root && !isCodeyOwned(root)) {
            if (addPendingScanRoot(root)) processedNodes += 1;
          }
          continue;
        }
        if (isCodeyOwned(element)) continue;
        const threadRow = element.closest?.(sidebarThreadRowSelector)
          || targetContext.threadRow;
        if (threadRow) {
          if (addPendingScanRoot(threadRow)) processedNodes += 1;
          continue;
        }
        if (!containsRelevantElement(element, relevanceCache, addedSelector)) continue;
        if (addPendingScanRoot(addedSubtreeScanRoot(element))) processedNodes += 1;
        // 会话标记可能和侧栏一起挂载，此时新页面还没有轮次。
        if (
          hasSelection && !pendingMessageSelectionScan
          && !element.matches(conversationTurnSelector)
          && (element.matches(sessionIdentitySelector) || element.querySelector(sessionIdentitySelector))
        ) {
          queueToolbarSync();
        }
      }
      for (const node of mutation.removedNodes || []) {
        const element = node instanceof HTMLElement ? node : null;
        if (!element) continue;
        if (targetContext.threadRow && !isCodeyOwned(target)) {
          if (addPendingScanRoot(targetContext.threadRow)) processedNodes += 1;
          continue;
        }
        if (!containsRelevantElement(element, removalRelevanceCache, removedSelector)) continue;
        if (hasSelection && !element.matches(conversationTurnSelector)
          && !element.querySelector(conversationTurnSelector)) {
          queueToolbarSync();
          continue;
        }
        if (target && !isCodeyOwned(target)) removalTargets.add(target);
      }
    }
    removalTargets.forEach((target) => {
      const topologyRoot = addedSubtreeScanRoot(target) || nearestScanRoot(target);
      const rows = topologyRoot ? messageSelectionRowsWithin(topologyRoot) : [];
      if (!rows.length) queueToolbarSync();
      rows.forEach((row) => {
        delete row.dataset.codeySelectionSignature;
      });
      if (addPendingScanRoot(topologyRoot)) processedNodes += 1;
    });
    if (pendingScanCount()) {
      scheduleIncrementalScan(null);
    }
    if (sawNonTurnMutation && !completionReconcileCheckTimer && !completionReconcileInFlight) {
      completionReconcileCheckTimer = window.setTimeout(() => {
        completionReconcileCheckTimer = 0;
        void reconcileStaleCompletedTask();
      }, completionReconcileMutationDelayMs);
    }
    return processedNodes;
  };
  const sessionToolMutationOptions = {

    attributes: true,
    attributeOldValue: true,
    attributeFilter: [
      "aria-expanded",
      "class",
      "data-turn-key",
      "data-id",
      "data-testid",
      "data-above-composer-conversation-id",
      "data-app-action-sidebar-thread-active",
      "data-app-action-sidebar-thread-host-id",
      "data-app-action-sidebar-thread-id",
      sidebarArchiveThreadIdAttribute,
      "data-app-action-sidebar-thread-kind",
      "data-app-action-sidebar-thread-title",
      "data-app-action-sidebar-project-id",
      "data-app-action-sidebar-project-list-id",
      "data-app-action-sidebar-project-row",
      "data-app-action-sidebar-section-heading",
      "data-app-action-sidebar-section-toggle",
      sidebarProjectShowAllAttribute,
    ],
    childList: true,
    subtree: true,
  };
  const mutationDispatcher = window.__codeyMutationDispatcher;
  // 通过共享分发器接入时，将 class 与 oldValue 收敛到侧栏容器，避免流式输出全局唤醒。
  const globalSessionToolMutationOptions = {
    attributes: true,
    attributeFilter: sessionToolMutationOptions.attributeFilter.filter((attribute) => attribute !== "class"),
    childList: true,
    subtree: true,
  };
  const sidebarClassMutationOptions = {
    attributes: true,
    attributeOldValue: true,
    attributeFilter: ["class"],
    subtree: true,
  };
  const sidebarClassContainerSelector = [
    sidebarProjectListSelector,
    "[data-app-action-sidebar-section]",
    sidebarThreadRowSelector,
  ].join(", ");
  let usingMutationDispatcher = false;
  let sidebarClassObserver = null;
  let observedSidebarRoots = new WeakSet();
  const resolveSidebarClassTarget = (node) => {
    if (!(node instanceof HTMLElement)) return null;
    const shell = node.closest("aside, nav");
    // 项目组展开后数百行共用一个导航栏。已经订阅的容器无需为每一行重查整棵子树。
    if (shell && observedSidebarRoots.has(shell)) return shell;
    if (shell && !shell.closest(conversationTurnSelector) && !shell.querySelector(conversationTurnSelector)) {
      return shell;
    }
    return node.closest?.(`${sidebarProjectListSelector}, [data-app-action-sidebar-section]`) || node;
  };
  function syncSidebarClassObserver(root = document) {
    if (!usingMutationDispatcher || disposed || typeof MutationObserver !== "function") return;
    for (const node of queryWithin(root, sidebarClassContainerSelector)) {
      const target = resolveSidebarClassTarget(node);
      if (!target || observedSidebarRoots.has(target)) continue;
      observedSidebarRoots.add(target);
      sidebarClassObserver ||= new MutationObserver(handleSessionToolMutations);
      sidebarClassObserver.observe(target, sidebarClassMutationOptions);
    }
  }
  let sessionToolObserver = null;
  const installedIntervals = [];
  const installedListeners = [];
  disposeInstall = () => {
    if (disposed) return;
    disposed = true;
    batchExportStop?.();
    try { sessionToolObserver?.disconnect?.(); } catch {}
    try { sidebarClassObserver?.disconnect?.(); } catch {}
    sidebarClassObserver = null;
    observedSidebarRoots = new WeakSet();
    usingMutationDispatcher = false;
    for (const [target, type, handler, options] of installedListeners) {
      try { target.removeEventListener?.(type, handler, options); } catch {}
    }
    for (const id of installedIntervals) window.clearInterval?.(id);
    for (const id of [
      scanTimer,
      watcherWakeTimer,
      threadUpdatedAtFetchTimer,
      completionReconcileCheckTimer,
    ]) {
      window.clearTimeout(id);
    }
    if (deferredMutationFlushUsesAnimationFrame) {
      window.cancelAnimationFrame?.(deferredMutationFlushHandle);
    } else {
      window.clearTimeout(deferredMutationFlushHandle);
    }
    if (initialScanUsesIdleCallback) window.cancelIdleCallback?.(initialScanHandle);
    else window.clearTimeout(initialScanHandle);
    hideSidebarActionTooltip();
    for (const id of threadRunningRecheckTimers.values()) window.clearTimeout(id);
    threadRunningRecheckTimers.clear();
    pendingScanRoots.clear();
    pendingScanRootsByIdentity.clear();
    pendingMessageSelectionScan = null;
    pendingScanRootsByNode = new WeakMap();
    deferredMutationBatches.length = 0;
    deferredMutationSourceQueue.length = 0;
    deferredMutationInputQueue.length = 0;
    deferredMutationTaskCount = 0;
    deferredMutationNodeCount = 0;
    deferredMutationInputRecordCount = 0;
    deferredMutationInputNodeCount = 0;
    deferredMutationFlushScheduled = false;
    deferredMutationFlushUsesAnimationFrame = false;
    deferredMutationIdentityIndex.clear();
    updateSessionMutationPending();
    pendingThreadUpdatedAtRefs.clear();
    threadUpdatedAtRows.clear();
    imeComposingTarget = null;
    imeCompositionEndedTarget = null;
    imeCompositionEndedAt = 0;
    pendingSessionDeleteDialog = null;
    confirmedSessionDeletes = null;
    // Native-operation timeout promises must still settle after disposal.
    // Resource cleanup timers (toast, file input, object URL) also finish.
    if (window.__codeyShowRuntimeToast === showRuntimeToast) delete window.__codeyShowRuntimeToast;
    if (window.__codeyReadAccountRateLimits === readAccountRateLimits) delete window.__codeyReadAccountRateLimits;
    if (window.__codeyReloadMcpServers === reloadMcpServers) delete window.__codeyReloadMcpServers;
    if (window.__codeyCleanupDeletedSessionWebviews === cleanupDeletedSessionWebviews) {
      delete window.__codeyCleanupDeletedSessionWebviews;
    }
    window.__codeySessionToolsInjectLoaded = false;
  };
  window.__codeyCleanupDeletedSessionWebviews = cleanupDeletedSessionWebviews;
  window.__codeySessionToolsInstall = {
    cleanupDeletedSessionWebviews,
    dispose: disposeInstall,
    exportSession,
    openBatchExport,
    openOfficialSessionDelete,
    tooltip: {
      show: scheduleSidebarActionTooltip,
      hide(button) {
        if (!button || sidebarActionTooltipAnchor === button) hideSidebarActionTooltip();
      },
    },
  };
  addStyle();
  if (typeof mutationDispatcher?.subscribe === "function") {
    const unsubscribe = mutationDispatcher.subscribe(
      handleSessionToolMutations,
      globalSessionToolMutationOptions,
    );
    sessionToolObserver = { disconnect: unsubscribe };
    if (mutationDispatcher.snapshot?.().observerInstalled) {
      usingMutationDispatcher = true;
      syncSidebarClassObserver(document);
    } else {
      unsubscribe?.();
      sessionToolObserver = null;
    }
  }
  if (!sessionToolObserver) {
    sessionToolObserver = new MutationObserver(handleSessionToolMutations);
    sessionToolObserver.observe(document.documentElement, sessionToolMutationOptions);
  }
  // forceRefresh bypasses the per-session throttle and re-fetches official
  // thread metadata for every sidebar row, so alt-tabbing must stay debounced.
  let lastForcedThreadTimeRefresh = 0;
  const forcedThreadTimeRefreshIntervalMs = 10_000;
  const refreshThreadUpdatedTimesOnReturn = () => {
    const now = Date.now();
    if (now - lastForcedThreadTimeRefresh < forcedThreadTimeRefreshIntervalMs) return;
    lastForcedThreadTimeRefresh = now;
    refreshTrackedThreadUpdatedTimes(true);
  };
  const reconcileOnVisible = () => {
    if (document.visibilityState !== "hidden") {
      refreshThreadUpdatedTimesOnReturn();
      void reconcileStaleCompletedTask();
    }
  };
  if (typeof document.addEventListener === "function") {
    const pointerdownOptions = { capture: true, passive: true };
    installedListeners.push(
      [document, "visibilitychange", wakeSessionWatcher, undefined],
      [document, "visibilitychange", reconcileOnVisible, undefined],
      [document, "pointerdown", wakeSessionWatcher, pointerdownOptions],
      [document, "keydown", wakeSessionWatcherFromKey, true],
      [document, "submit", handleDeleteDialogSubmitCapture, true],
      [document, "click", handleDeleteDialogClickCapture, true],
    );
    document.addEventListener("visibilitychange", wakeSessionWatcher);
    document.addEventListener("visibilitychange", reconcileOnVisible);
    document.addEventListener("pointerdown", wakeSessionWatcher, pointerdownOptions);
    document.addEventListener("keydown", wakeSessionWatcherFromKey, true);
    document.addEventListener("submit", handleDeleteDialogSubmitCapture, true);
    document.addEventListener("click", handleDeleteDialogClickCapture, true);
  }
  if (typeof window.addEventListener === "function") {
    installedListeners.push(
      [window, "compositionstart", handleWindowCompositionStart, true],
      [window, "compositionend", handleWindowCompositionEnd, true],
      [window, "keydown", handleWindowCaptureKeyDown, true],
    );
    window.addEventListener("compositionstart", handleWindowCompositionStart, true);
    window.addEventListener("compositionend", handleWindowCompositionEnd, true);
    window.addEventListener("keydown", handleWindowCaptureKeyDown, true);
    for (const type of ["focus", "pageshow"]) {
      for (const handler of [wakeSessionWatcher, refreshThreadUpdatedTimesOnReturn, reconcileStaleCompletedTask]) {
        installedListeners.push([window, type, handler, undefined]);
      }
    }
    window.addEventListener("focus", wakeSessionWatcher);
    window.addEventListener("focus", refreshThreadUpdatedTimesOnReturn);
    window.addEventListener("focus", reconcileStaleCompletedTask);
    window.addEventListener("pageshow", wakeSessionWatcher);
    window.addEventListener("pageshow", refreshThreadUpdatedTimesOnReturn);
    window.addEventListener("pageshow", reconcileStaleCompletedTask);
  }
  if (typeof window.setInterval === "function") {
    installedIntervals.push(window.setInterval(() => {
      void reconcileStaleCompletedTask();
    }, completedTaskReconcileIntervalMs));
    installedIntervals.push(window.setInterval(() => {
      if (document.visibilityState === "hidden") return;
      refreshTrackedThreadUpdatedTimes(false);
    }, threadTimestampRefreshIntervalMs));
  }
  window.__codeySessionToolsInjectLoaded = true;
  window.__codeySessionToolsInjectLoading = false;
  void reconcileStaleCompletedTask();
  scheduleInitialScan();
  } catch (error) {
    window.__codeySessionToolsInjectLoading = false;
    disposeInstall?.();
    // 已销毁或尚未完成的安装都不该继续对外可见。
    delete window.__codeySessionToolsInstall;
    throw error;
  }
})();
