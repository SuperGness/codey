(() => {
  if (window.__codeySecurityWarningShieldInstalled) return;
  window.__codeySecurityWarningShieldInstalled = true;

  const configEventName = "codey:config-changed";
  const injectionStatusId = "security-warning-shield";
  const injectionStatusChangedEvent = "codey-injection-status-changed";
  const dismissedAttribute = "data-codey-security-warning-dismissed";
  const sessionActionPatterns = [
    /^dismiss full access warning for this session$/i,
    /^在此会话中关闭完整访问权限警告$/,
    /^關閉此工作階段的完整存取權限警告$/,
  ];
  const warningTitleMessageId = "composer.fullAccessWarning.title";
  const warningPersistentActionMessageId = "composer.fullAccessWarning.dismissForThirtyDays";
  const confirmFullAccessTitleMessageIds = [
    "composer.mode.agentMode.ultraFullAccessConfirm.title",
    "composer.mode.agentMode.ultraFullAccessConfirm.title.pro",
  ];
  const confirmFullAccessActionMessageId =
    "composer.mode.agentMode.ultraFullAccessConfirm.continueWithFullAccess";
  const persistentActionPatterns = [
    /^don['’]t show again$/i,
    /^(?:不再显示|不再顯示|不要再顯示)$/,
  ];
  const actionPatterns = [
    ...persistentActionPatterns,
    ...sessionActionPatterns,
  ];
  const titlePatterns = [
    /\bfull access is on\b/i,
    /完整(?:访问权限已开启|存取權限?已開啟)/,
  ];
  const riskPatterns = [
    /without your approval/i,
    /risk of data loss/i,
    /无需你的?批准|無須(?:你的核准|經你批准)/,
    /数据丢失|資料遺失/,
  ];
  const conversationTurnSelector = "[data-turn-key]";
  const warningSurfaceSelector = [
    "dialog",
    "[role='dialog']",
    "[role='alertdialog']",
    "[aria-modal='true']",
    ".ProseMirror",
    "[contenteditable='true']",
    "[role='textbox']",
    "[data-app-action-sidebar-section]",
    "[data-app-action-sidebar-thread-row]",
    "[data-app-action-sidebar-project-row]",
    "[data-above-composer-portal]",
    "[data-radix-popper-content-wrapper]",
  ].join(", ");
  let enabled = false;
  let scanTimer = 0;
  let unsubscribeMutations = null;

  const publishInjectionStatus = () => {
    const status = enabled ? "effective" : "inactive";
    const detail = enabled
      ? "安全提示屏蔽已启用"
      : "控制器已就绪，当前屏蔽策略关闭";
    window.__codeySharedRuntime?.publishInjectionStatus?.(injectionStatusId, status, detail);
  };

  // innerText forces a layout flush. Read visible text and accessible labels
  // directly so icon-only controls remain layout-free as well.
  const normalizedValue = (value) => String(value || "").replace(/\s+/g, " ").trim();
  const normalizedText = (element) => normalizedValue(element?.textContent);
  const normalizedControlLabels = (control) => [
    control?.getAttribute?.("aria-label"),
    control?.textContent,
  ].map(normalizedValue).filter(Boolean);
  const matchesAny = (value, patterns) => patterns.some((pattern) => pattern.test(value));

  const readReactInternalProperty = (element, prefix) => {
    if (!element || typeof element !== "object") return null;
    try {
      const keys = Object.keys(element);
      for (let index = 0; index < keys.length; index += 1) {
        const key = keys[index];
        if (key.startsWith(prefix)) return element[key] || null;
      }
    } catch {
      return null;
    }
    return null;
  };

  const matchesIntlMessageId = (id, expectedId) => (
    typeof id === "string"
    && (Array.isArray(expectedId) ? expectedId.includes(id) : id === expectedId)
  );

  const hasIntlMessageId = (node, expectedId, depth = 0) => {
    if (!node || depth > 4 || typeof node !== "object") return false;
    try {
      if (Array.isArray(node)) {
        for (let index = 0; index < node.length && index < 32; index += 1) {
          if (hasIntlMessageId(node[index], expectedId, depth + 1)) return true;
        }
        return false;
      }
      const props = node.props;
      if (!props || typeof props !== "object") return false;
      if (matchesIntlMessageId(props.id, expectedId)) return true;
      return hasIntlMessageId(props.children, expectedId, depth + 1);
    } catch {
      return false;
    }
  };

  const hasControlIntlMessageId = (control, expectedId) => {
    try {
      const reactProps = readReactInternalProperty(control, "__reactProps$");
      if (hasIntlMessageId(reactProps?.children, expectedId)) {
        return true;
      }
      const hostFiber = readReactInternalProperty(control, "__reactFiber$");
      if (!hostFiber) return false;
      if (hasIntlMessageId(hostFiber.memoizedProps?.children, expectedId)) {
        return true;
      }
      if (!hostFiber.child) return false;
      const queue = [hostFiber.child];
      let visited = 0;
      while (queue.length && visited < 12) {
        const fiber = queue.shift();
        if (!fiber || typeof fiber !== "object") continue;
        visited += 1;
        if (matchesIntlMessageId(fiber.memoizedProps?.id, expectedId)) {
          return true;
        }
        if (fiber.child) queue.push(fiber.child);
        if (fiber.sibling) queue.push(fiber.sibling);
      }
    } catch {
      return false;
    }
    return false;
  };

  const isPersistentWarningIntlControl = (control) => (
    hasControlIntlMessageId(control, warningPersistentActionMessageId)
  );

  const isConfirmFullAccessIntlControl = (control) => (
    hasControlIntlMessageId(control, confirmFullAccessActionMessageId)
  );

  const isSessionWarningIntlControl = (control) => {
    try {
      const hostFiber = readReactInternalProperty(control, "__reactFiber$");
      if (!hostFiber?.return) return false;
      const reactProps = readReactInternalProperty(control, "__reactProps$");
      const controlAriaLabel = control?.getAttribute?.("aria-label");
      const controlOnClick = reactProps?.onClick ?? hostFiber.memoizedProps?.onClick;
      let fiber = hostFiber.return;
      for (let step = 0; fiber && step < 6; step += 1) {
        const props = fiber.memoizedProps;
        const dismissAction = props?.dismissAction;
        if (
          typeof dismissAction?.onClick === "function"
          && hasIntlMessageId(props?.primaryAction?.label, warningPersistentActionMessageId)
          && (
            (
              typeof dismissAction.ariaLabel === "string"
              && dismissAction.ariaLabel.length > 0
              && controlAriaLabel === dismissAction.ariaLabel
            )
            || controlOnClick === dismissAction.onClick
          )
        ) {
          return true;
        }
        fiber = fiber.return;
      }
    } catch {
      return false;
    }
    return false;
  };

  const isWarningIntlContainer = (element) => {
    try {
      const hostFiber = readReactInternalProperty(element, "__reactFiber$");
      let fiber = hostFiber?.return || null;
      for (let step = 0; fiber && step < 16; step += 1) {
        if (typeof fiber.type === "string") break;
        const props = fiber.memoizedProps;
        if (
          (
            typeof props?.onDismissForThirtyDays === "function"
            && typeof props?.onDismissForSession === "function"
          )
          || (
            typeof props?.onContinueWithFullAccess === "function"
            && typeof props?.onContinueWithFallback === "function"
          )
          || hasIntlMessageId(props?.title, warningTitleMessageId)
          || hasIntlMessageId(props?.title, confirmFullAccessTitleMessageIds)
          || hasIntlMessageId(props?.primaryAction?.label, warningPersistentActionMessageId)
        ) {
          return true;
        }
        fiber = fiber.return;
      }
    } catch {
      return false;
    }
    return false;
  };

  const isPersistentWarningControl = (control) => (
    isPersistentWarningIntlControl(control)
    || isConfirmFullAccessIntlControl(control)
    || normalizedControlLabels(control).some((label) => (
      matchesAny(label, persistentActionPatterns)
    ))
  );

  const isWarningActionControl = (control) => (
    isPersistentWarningIntlControl(control)
    || isConfirmFullAccessIntlControl(control)
    || isSessionWarningIntlControl(control)
    || normalizedControlLabels(control).some((label) => (
      matchesAny(label, actionPatterns)
    ))
  );

  const hasWarningControl = (root) => (
    [...(root.querySelectorAll?.("button, [role=button]") || [])]
      .some((control) => isWarningActionControl(control))
  );

  const hasMountedWarning = (root) => (
    isWarningIntlContainer(root)
    || matchesAny(normalizedText(root), titlePatterns)
    || hasWarningControl(root)
  );

  const shouldSkipMountedTurnMutation = (mutation, target) => {
    if (
      (mutation.type !== "childList" && mutation.type !== "characterData")
      || !target?.closest?.(conversationTurnSelector)
    ) {
      return false;
    }
    const targetSurface = target.closest?.(warningSurfaceSelector);
    const targetPortal = target.closest?.("[data-above-composer-portal], [data-radix-popper-content-wrapper]");
    if (
      targetSurface
      && (
        targetSurface !== targetPortal
        || (targetPortal && hasMountedWarning(targetPortal))
      )
    ) {
      return false;
    }
    return ![...(mutation.addedNodes || [])].some((node) => (
      node instanceof Element
      && (
        node.matches?.(warningSurfaceSelector) && hasMountedWarning(node)
        || [...(node.children || [])].some((child) => (
          child.matches?.(warningSurfaceSelector)
          || child.querySelector?.(warningSurfaceSelector)
        ))
      )
    ));
  };

  const confirmDialogSelector =
    "dialog, [role='dialog'], [role='alertdialog'], [aria-modal='true']";

  const warningContainerFor = (control) => {
    const isConfirmControl = isConfirmFullAccessIntlControl(control);
    let candidate = control?.parentElement || null;
    let dialogCandidate = null;
    let textCandidate = null;
    for (let depth = 0; candidate && depth < 8; depth += 1) {
      if (candidate === document.body || candidate === document.documentElement) break;
      if (isWarningIntlContainer(candidate)) return candidate;
      if (isConfirmControl && !dialogCandidate && candidate.matches?.(confirmDialogSelector)) {
        dialogCandidate = candidate;
      }
      if (!textCandidate) {
        const text = normalizedText(candidate);
        if (matchesAny(text, titlePatterns) && matchesAny(text, riskPatterns)) {
          textCandidate = candidate;
        }
      }
      candidate = candidate.parentElement;
    }
    return dialogCandidate || textCandidate;
  };

  const createContinuation = (root, continuation = null) => (
    window.__codeySharedRuntime.createElementContinuation(root, continuation)
  );
  const hasContinuation = (continuation) => (
    window.__codeySharedRuntime.hasElementContinuation(continuation)
  );

  const controlsWithin = (
    root,
    { continuation = null, remaining = null } = {},
  ) => {
    const controls = [];
    const traversal = window.__codeySharedRuntime.walkElementsBudgeted(
      root,
      (element) => {
        if (element.matches?.("button, [role=button]")) controls.push(element);
      },
      { continuation, remaining },
    );
    scannedElements += traversal.visited;
    childExpansions += traversal.childExpansions;
    scanCount += 1;
    return {
      continuation: traversal.continuation,
      controls,
      visited: traversal.visited,
    };
  };

  let scheduleScan = () => {};
  let addPendingRoot = () => {};

  const findPersistentControlInContainer = (container) => {
    const stack = [...(container?.children || [])];
    let visited = 0;
    while (stack.length && visited < 32) {
      const element = stack.shift();
      if (!(element instanceof Element)) continue;
      visited += 1;
      if (
        !element.disabled
        && element.getAttribute?.(dismissedAttribute) !== "true"
        && element.matches?.("button, [role=button]")
        && isPersistentWarningControl(element)
      ) {
        return element;
      }
      if (element.children?.length) {
        stack.push(...element.children);
      }
    }
    return null;
  };

  const dismissWarnings = (root = document, controls = null) => {
    if (!enabled) return 0;
    const traversal = controls
      ? { controls }
      : controlsWithin(root);
    let dismissed = 0;
    for (const control of traversal.controls) {
      if (control.disabled || control.getAttribute?.(dismissedAttribute) === "true") {
        continue;
      }
      if (!isWarningActionControl(control)) continue;
      const container = warningContainerFor(control);
      if (!container || container.getAttribute?.(dismissedAttribute) === "true") continue;
      const targetControl = isPersistentWarningControl(control)
        ? control
        : (findPersistentControlInContainer(container) || control);
      control.setAttribute?.(dismissedAttribute, "true");
      targetControl.setAttribute?.(dismissedAttribute, "true");
      container.setAttribute?.(dismissedAttribute, "true");
      targetControl.click?.();
      if (container.isConnected !== false) {
        container.style?.setProperty?.("display", "none", "important");
      }
      dismissed += 1;
    }
    if (!controls && hasContinuation(traversal.continuation)) {
      pendingRootStates.set(root, traversal.continuation);
      addPendingRoot(root);
      scheduleScan();
    }
    return dismissed;
  };

  const setEnabled = (next) => {
    const wasEnabled = enabled;
    enabled = next === true;
    if (!enabled) {
      if (scanTimer) {
        window.clearTimeout?.(scanTimer);
        scanTimer = 0;
      }
      pendingRoots.clear();
      unsubscribeMutations?.();
      unsubscribeMutations = null;
    } else if (!wasEnabled) {
      ensureObserver();
      addPendingRoot(document.documentElement);
      scheduleScan();
    }
    publishInjectionStatus();
    return enabled;
  };

  const refreshConfig = async () => {
    if (typeof window.__codexSessionDeleteBridge !== "function") {
      return setEnabled(false);
    }
    try {
      const config = await window.__codexSessionDeleteBridge("/settings/get", {});
      return setEnabled(config?.hideFullAccessWarning === true);
    } catch {
      return setEnabled(false);
    }
  };

  const pendingRoots = new Set();
  const pendingRootStates = new WeakMap();
  const pendingRootLimit = 32;
  const batchElementLimit = 160;
  let scanCount = 0;
  let scannedElements = 0;
  let childExpansions = 0;

  const mergeContinuations = (...continuations) => {
    const segments = [];
    const seenElements = new Set();
    for (const continuation of continuations) {
      for (const segment of continuation?.segments || []) {
        if (!segment.some((frame) => !seenElements.has(frame.element))) continue;
        for (const frame of segment) seenElements.add(frame.element);
        segments.push(segment);
      }
    }
    return { segments };
  };

  addPendingRoot = (root, continuation = pendingRootStates.get(root)) => {
    if (!(root instanceof Element) || root.isConnected === false) return;
    for (const pendingRoot of pendingRoots) {
      if (pendingRoot === root || pendingRoot.contains?.(root)) {
        const rootState = pendingRootStates.get(root);
        const pendingState = pendingRootStates.get(pendingRoot);
        if (hasContinuation(rootState) || hasContinuation(pendingState)) {
          pendingRootStates.set(
            pendingRoot,
            mergeContinuations(
              pendingState,
              hasContinuation(rootState)
                ? rootState
                : createContinuation(root, pendingState),
            ),
          );
        }
        return;
      }
    }
    let mergedContinuation = pendingRootStates.get(root) || pendingRootStates.get(
      [...pendingRoots].find((pendingRoot) => pendingRoot.contains?.(root)),
    ) || { segments: [] };
    for (const pendingRoot of [...pendingRoots]) {
      if (!root.contains?.(pendingRoot)) continue;
      mergedContinuation = mergeContinuations(
        mergedContinuation,
        pendingRootStates.get(pendingRoot) || createContinuation(pendingRoot),
      );
      pendingRoots.delete(pendingRoot);
      pendingRootStates.delete(pendingRoot);
    }
    // Keep the bounded set local. Under a long streaming burst, retain the
    // newest roots so a warning mounted later still gets scanned.
    if (pendingRoots.size >= pendingRootLimit) {
      const evicted = pendingRoots.values().next().value;
      pendingRoots.delete(evicted);
      pendingRootStates.delete(evicted);
    }
    pendingRoots.add(root);
    mergedContinuation = mergeContinuations(mergedContinuation, continuation);
    if (hasContinuation(mergedContinuation)) {
      pendingRootStates.set(root, mergedContinuation);
    }
  };

  scheduleScan = () => {
    if (!enabled || scanTimer || !pendingRoots.size) return;
    scanTimer = window.setTimeout(() => {
      scanTimer = 0;
      const roots = [...pendingRoots];
      pendingRoots.clear();
      const remaining = { value: batchElementLimit };
      const skippedRoots = [];
      while (roots.length && remaining.value > 0) {
        const root = roots.shift();
        const state = pendingRootStates.get(root);
        pendingRootStates.delete(root);
        if (root.isConnected !== false) {
          const continuation = state || createContinuation(root);
          const traversal = controlsWithin(root, {
            continuation,
            remaining,
          });
          if (traversal.controls.length) {
            dismissWarnings(root, traversal.controls);
          }
          if (hasContinuation(traversal.continuation)) {
            pendingRootStates.set(root, traversal.continuation);
            skippedRoots.push(root);
          }
        }
      }
      skippedRoots.push(...roots);
      skippedRoots.forEach((root) => {
        addPendingRoot(root, pendingRootStates.get(root));
      });
      scheduleScan();
    }, 40);
  };

  const ensureObserver = () => {
    if (
      unsubscribeMutations
      || !window.__codeyMutationDispatcher
      || !document.documentElement
    ) {
      return;
    }
    unsubscribeMutations = window.__codeyMutationDispatcher.subscribe((mutations) => {
      if (!enabled) return;
      const batchRoots = new Map();
      const addBatchRoot = (root, immediate) => {
        if (!(root instanceof Element)) return;
        for (const [candidate, candidateImmediate] of batchRoots) {
          if (candidate === root || candidate.contains?.(root)) {
            if (!immediate && candidateImmediate) batchRoots.set(candidate, false);
            return;
          }
        }
        for (const candidate of [...batchRoots.keys()]) {
          if (root.contains?.(candidate)) batchRoots.delete(candidate);
        }
        batchRoots.set(root, immediate);
      };
      for (const mutation of mutations) {
        if (!(mutation.addedNodes?.length > 0)) continue;
        // The warning label often arrives as a text node inside an existing
        // button, so scan that button instead of its arbitrary parent subtree.
        const target = mutation.target instanceof Element
          ? mutation.target
          : mutation.target?.parentElement;
        if (shouldSkipMountedTurnMutation(mutation, target)) continue;
        const targetSurface = target?.closest?.(warningSurfaceSelector);
        const targetPortal = target?.closest?.("[data-above-composer-portal], [data-radix-popper-content-wrapper]");
        if (
          targetSurface
          && targetPortal
          && hasMountedWarning(targetSurface)
        ) {
          addBatchRoot(targetSurface, false);
        }
        if (target) {
          const scanRoot = target.closest?.("button, [role=button]");
          if (scanRoot) addBatchRoot(scanRoot, true);
          const warningSurface = target.closest?.(warningSurfaceSelector);
          if (warningSurface) addBatchRoot(warningSurface, false);
        }
        for (const node of mutation.addedNodes) {
          if (!(node instanceof Element)) continue;
          // Check a direct control now. A wrapper can contain a large streaming
          // subtree, so defer that traversal to the next short batch.
          addBatchRoot(node, node.matches?.("button, [role=button]") === true);
        }
      }
      const remaining = { value: batchElementLimit };
      for (const [root, immediate] of batchRoots) {
        if (!immediate) {
          addPendingRoot(root);
          continue;
        }
        if (root.isConnected === false) continue;
        if (remaining.value <= 0) {
          addPendingRoot(root);
          continue;
        }
        const traversal = controlsWithin(root, { remaining });
        // Unrelated streaming subtrees usually contain no action controls.
        // Drop them here so text updates never queue another button walk.
        if (!traversal.controls.length && !hasContinuation(traversal.continuation)) {
          continue;
        }
        dismissWarnings(root, traversal.controls);
        if (hasContinuation(traversal.continuation)) {
          pendingRootStates.set(root, traversal.continuation);
          addPendingRoot(root);
        }
      }
      scheduleScan();
    }, { childList: true });
  };

  window.addEventListener?.(configEventName, (event) => {
    const config = event?.detail?.config || event?.detail;
    if (config && typeof config.hideFullAccessWarning === "boolean") {
      setEnabled(config.hideFullAccessWarning);
    } else {
      void refreshConfig();
    }
  });
  window.__codeySecurityWarningShield = {
    get enabled() {
      return enabled;
    },
    dismissWarnings,
    refreshConfig,
    setEnabled,
    snapshot: () => Object.freeze({
      batchElementLimit,
      childExpansions,
      pendingRoots: pendingRoots.size,
      scanCount,
      scannedElements,
    }),
  };

  void refreshConfig();
})();
