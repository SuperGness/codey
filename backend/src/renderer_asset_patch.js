// Codex 渲染进程资产源补丁。原本是主进程 protocol.handle 里对 app:// 响应
// 做改写的纯函数部分；Electron fuse 关闭后主进程注入不可用，改由 Codey 的补丁
// 服务在 Fetch 响应暂停时逐资产调用 globalThis.__codeyRendererPatchEntry 完成
// 同样的改写，结果按资产文件名缓存在 Codey 侧。
// 本文件只依赖页面 JS 环境，不使用任何 Node/Electron API。
(() => {
  // 渲染进程没有 --codey-record-error 子进程可写：补丁失败经 CDP
  // Runtime.addBinding 暴露的 __codeyPatchLog 回传给 Rust 记录。
  const recordCodeyPatchFailure = (operation, error, context = {}) => {
    try {
      const message = error instanceof Error
        ? `${error.name}: ${error.message}${error.stack ? `\n${error.stack}` : ""}`
        : String(error || "unknown patch failure");
      const record = JSON.stringify({ operation, message, context });
      const reporter = globalThis.__codeyPatchLog;
      if (typeof reporter === "function") {
        reporter(record);
      } else {
        console.error("[Codey]", record);
      }
    } catch {}
  };
  const maxRendererPatchFailureKeys = 64;
  const rendererPatchFailuresByUrl = new Map();
  const rendererPatchSourceFingerprint = (source) => {
    // Failed-gate caching changes whether later regexes run. Include the full
    // source fingerprint so a same-sized asset from a newer Codex build cannot
    // inherit the previous build's incompatibility result.
    let hash = 2166136261;
    for (let index = 0; index < source.length; index += 1) {
      hash ^= source.charCodeAt(index);
      hash = Math.imul(hash, 16777619);
    }
    return `${source.length}:${hash >>> 0}`;
  };
  let activeRendererPatchFailures = null;
  // Each renderer gate is optional and independent. Codex bundles are minified
  // and reshape between releases, so a single drifted anchor must skip only its
  // own gate — never discard the sibling gates that are still compatible. That
  // is what previously hid the whole Fast/service-tier control on the builds
  // where one unrelated anchor moved: an exception here aborted every gate on
  // the asset. Log and return the source unchanged so the rest still apply.
  // 只截取传入的静态资产源码，不读取输入框、会话状态或凭据。
  const rendererGateDiagnosticAnchors = [
    ".tierUnavailable(",
    "serviceTierAccess:",
    "supportsIndependentSpeedModes",
    "includeUltraReasoningEffort",
    "onContinueWithFullAccess:",
    "chatGptConversationQueryById$",
    "renderer_workload_snapshot",
    "submitDisabledReasons:",
    "sourceWorkspaceRoot:",
    "CheckoutPersonalWebviewHost",
    "totalASTLRUCacheSize:",
    "orbit-character-preloaded",
    "\"general-settings\",\"appearance\",\"keyboard-shortcuts\"",
    "\"orbit.navigation\"",
    "PerformanceEventTiming",
    "this.eventObserver=new PerformanceObserver",
    "EventLoopBlockRenderer",
    "ensureObserver(\"long-animation-frame\")",
    "_pending_observations",
    "Reached the post-login Statsig bootstrap deadline",
    "CodexStatsigProvider.async.identity",
    "useStatsigInternalClientFactoryAsync=function(",
    "review.fileSource.breadcrumb.ariaLabel",
    "tokenizeTimeLimit:0",
    "data-pierre-editor-surface",
    "workspace-file-copy-contents",
    "operationSource:\"turn_diff_analytics\"",
    ".appServices.customAvatars.load()",
    "KO:()=>5e3",
    "chatgpt-work-flat-project-sidebar-mode-v2",
    "bluetooth_signal_ready",
    "removeConversationBrowserStateIfEmpty(",
    "request-user-input-auto-resolution-changed",
    "isComputerUseGateEnabled:",
    "desktopApplication?.setFeatures(",
    "\"lsp-configured-languages\"",
    "workedCompletedAtMs:",
    "{isTurnInProgress:",
    "routeBookmark:{scrollTop:",
    "transcript.flushMeasuredHeights",
    "subscribe-live-query",
    "git-live-query-failed",
    "isWaitingForFallback:",
    "defaultModel?.defaultReasoningEffort??\"medium\"",
    "codex.userMessage.sendEditedMessage",
    "isSendBlockedNow",
  ];
  const rendererGateFailureExcerpts = (source) => {
    const excerpts = [];
    const ranges = [];
    for (const anchor of rendererGateDiagnosticAnchors) {
      if (excerpts.length >= 2) break;
      const index = source.indexOf(anchor);
      if (index < 0) continue;
      if (ranges.some(([start, end]) => index >= start && index < end)) continue;
      const start = Math.max(0, index - 120);
      const end = Math.min(source.length, start + 640);
      ranges.push([start, end]);
      excerpts.push(
        source
          .slice(start, end)
          .replace(/[^\x20-\x7E]/g, "?"),
      );
    }
    return excerpts;
  };
  const recordIncompatibleRendererGate = (source, name, matchCount) => {
    activeRendererPatchFailures.add(name);
    const message =
      `Codey skipped an incompatible Codex renderer patch: ${name} gate matched ${matchCount} times`;
    const context = { matchCount };
    const excerpts = rendererGateFailureExcerpts(source);
    if (excerpts.length) context.excerpts = excerpts;
    recordCodeyPatchFailure(`renderer_patch:${name}`, message, context);
    try {
      console.error(message);
    } catch {}
    return source;
  };
  const replaceUniqueRendererGate = (source, pattern, replacement, name) => {
    // app:// assets can be requested repeatedly during reloads or renderer
    // recovery. A gate already known to be incompatible with the exact same
    // source must remain skipped without rerunning its full-bundle regexes or
    // spawning another error-log helper.
    if (activeRendererPatchFailures?.has(name)) return source;
    const gates = Array.isArray(pattern) ? pattern : [{ pattern, replacement }];
    let matchCount = 0;
    let patched = source;
    for (const gate of gates) {
      let gateCount = 0;
      const candidate = source.replace(gate.pattern, (...args) => {
        gateCount += 1;
        return typeof gate.replacement === "function"
          ? gate.replacement(...args)
          : gate.replacement;
      });
      if (gateCount > 0 && matchCount === 0) patched = candidate;
      matchCount += gateCount;
    }
    if (matchCount !== 1) {
      return recordIncompatibleRendererGate(source, name, matchCount);
    }
    return patched;
  };
  const draftFactoryPattern = /=(?:\(0,[$\w]+\.[\w$]+\)|[$\w]+\.[\w$]+)\([$\w]+\.[\w$]+,[$\w]+=>\(\{isManuallyChanged:!1,modelSettings:null,serviceTier:null\}\)\)/g;
  // 把未手动选择的新草稿的推理强度初值换成 medium；管理员下发的新会话设置和
  // 草稿内的手动选择保持原样。返回改写后的源码；无法唯一识别时返回匹配次数。
  const patchNativeDraftReasoningEffort = (source) => {
    const hooks = [...source.matchAll(
      /function [$A-Z_a-z][$\w]*\(([$A-Z_a-z][$\w]*)\)\{(?:var [$\w,]+;)?let (?:[$A-Z_a-z][$\w]*,)*[$A-Z_a-z][$\w]*=\(0,[$A-Z_a-z][$\w]*\.c\)\(\d+\),\{((?=[^{}]*\bmanagedNewThreadModelSettings:)(?=[^{}]*\bdraftModelSettings:)(?=[^{}]*\bisNewThreadDraft:)[^{}]*)\}=\1,/g,
    )];
    if (hooks.length !== 1) return hooks.length;
    const hook = hooks[0];
    const bindings = Object.fromEntries(hook[2].split(",").map((entry) => entry.split(":")));
    const managed = bindings.managedNewThreadModelSettings;
    const draft = bindings.draftModelSettings;
    const isDraft = bindings.isNewThreadDraft;
    if (![managed, draft, isDraft].every((binding) => /^[$A-Z_a-z][$\w]*$/.test(binding ?? ""))) return 0;
    const hookEnd = source.indexOf("}function ", hook.index + hook[0].length);
    if (hookEnd < 0) return 0;
    const scope = source.slice(hook.index, hookEnd);
    const calls = [...scope.matchAll(/((?:\(0,[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*\)|[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*))\(\{userSavedModelString:/g)];
    if (calls.length !== 1) return calls.length;
    const resolver = calls[0][1];
    const call = `${resolver}({userSavedModelString:`;
    const callStart = source.indexOf(call, hook.index);
    const nextCall = callStart < 0 ? -1 : source.indexOf(call, callStart + 1);
    if (callStart < 0 || callStart > hookEnd || (nextCall >= 0 && nextCall < hookEnd)) return 0;
    // 参数里含有对象展开，按括号配对找到调用结尾。
    const argsStart = callStart + resolver.length + 1;
    let depth = 0;
    let argsEnd = -1;
    for (let index = argsStart; index < hookEnd; index += 1) {
      const char = source[index];
      if (char === "{" || char === "(" || char === "[") depth += 1;
      else if (char === "}" || char === ")" || char === "]") {
        depth -= 1;
        if (depth === 0) {
          argsEnd = index + 1;
          break;
        }
      }
    }
    if (argsEnd < 0 || source[argsEnd] !== ")") return 0;
    const args = source.slice(argsStart, argsEnd);
    // 模型不在目录中时沿用原生结果，模型不支持 medium 时由原生解析器回退。
    const replacement = `/*codey-new-thread-draft-defaults*/((__codeyArgs,__codeyResolved=${resolver}(__codeyArgs))=>${isDraft}&&${draft}==null&&${managed}==null&&__codeyArgs.listModelsData?.models?.some(e=>e.model===__codeyResolved.model)?${resolver}({...__codeyArgs,userSavedModelString:__codeyResolved.model,userSavedReasoningEffort:\`medium\`}):__codeyResolved)(${args})`;
    return source.slice(0, callStart) + replacement + source.slice(argsEnd + 1);
  };
  const patchNewThreadDraftDefaults = (source) => {
    const name = "new thread draft defaults";
    if (source.includes("/*codey-new-thread-draft-defaults*/")
      || activeRendererPatchFailures?.has(name)) return source;
    const patched = patchNativeDraftReasoningEffort(source);
    if (typeof patched !== "string") return recordIncompatibleRendererGate(source, name, patched);
    return patched;
  };
  // 每项改写的复合前置规则。资源一条都不命中时整段跳过；Codey 后端读取同一份
  // 规则表在 ASAR 离线扫描和把资源送进页面求值前预筛，allOf 按最长/最稀有字面量靠前排列。
  const rendererPatchRules = /*codey-renderer-patch-rules*/[
    { "allOf": ["modelSettingsPersistAsDefault:", "userSavedReasoningEffort:", "draftModelSettings:", "isNewThreadDraft:"] },
    { "allOf": ["isManuallyChanged:!1,modelSettings:null,serviceTier:null"] },
    { "allOf": ["submitDisabledReasons:", "CodexComposerAdapter", "resolvedHostId:", "let{agentMode:"] },
    { "allOf": ["codex.userMessage.sendEditedMessage", "blocksSend", "isSendBlockedNow"] },
    { "allOf": ["providerUsageNotice:", "imageGenerationLimit:null,onDismissImageGenerationLimit:null,rateLimit:", "canShowUsageBanners:", "lowerPriorityContent"] },
    { "allOf": ["CheckoutPersonalWebviewHost", "isPrewarm:!0"] },
    { "allOf": ["Desktop host did not provide its AppServerManager service"] },
    { "allOf": [".interruptConversation(", "\"user-stop\":\"system\""] },
    { "allOf": ["useUserMessageAdmission:", ".sendFollowUpMessage("] },
    { "allOf": ["onRequestDispatched:", ".startTurn("] },
    { "allOf": ["sourceWorkspaceRoot:", ".getThreadExecutionState(", "reasoningEffort:", "?.latestReasoningEffort??null", "forkConversationActions."] },
    { "allOf": ["includeUltraReasoningEffort:", "teamCatalog:", "1186680773"] },
    { "allOf": ["onContinueWithFullAccess:", "onContinueWithFallback:", "selectComposerModelAndReasoningEffort:"] },
    { "allOf": ["supportsIndependentSpeedModes", "ultrafast_mode", "\"default-service-tier\""] },
    { "allOf": [".tierUnavailable(", ".serviceTiers?.find("] },
    { "allOf": ["={serviceTierAccess:", ",isLoading:", "isPending:"] },
    { "allOf": ["\"renderer_workload_snapshot\"", ".collectAppStateSnapshot("] },
    { "allOf": ["activeInteractions=new Map", "beginCpuSampling", "this.heartbeatTimer=setInterval("] },
    { "allOf": ["totalASTLRUCacheSize:", "workerFactory:", "poolSize:"] },
    { "allOf": ["orbit-character-preloaded", "allow-same-origin"] },
    { "allOf": ["\"general-settings\",\"appearance\",\"keyboard-shortcuts\""] },
    { "allOf": ["ensureObserver(\"long-animation-frame\")", "ensureObserver(\"longtask\")"] },
    { "allOf": ["_pending_observations", "pending_age_ms", "setInterval("] },
    { "allOf": ["PerformanceEventTiming", "durationThreshold:16", "eventsSupported:"] },
    { "allOf": ["this.eventObserver=new PerformanceObserver", "durationThreshold:16"] },
    { "allOf": ["rendererHangDetectionEnabled", "EventLoopBlockRenderer"] },
    { "kind": "css", "allOf": [":has([data-state=open])"] },
    { "kind": "css", "allOf": [":has(:is(button[data-state=open]))"] },
    { "kind": "css", "allOf": ["[aria-modal=true]:not([data-state=closed])"] },
    { "kind": "css", "allOf": ["[data-codex-window-type=browser]", ":hover"] },
    { "kind": "css", "allOf": [":has(div:not([role=group]))~"] },
    { "allOf": ["setAppHost:function(", "setAppServices:function("] },
    { "allOf": ["Reached the post-login Statsig bootstrap deadline", ".abort("] },
    { "allOf": ["Timed out while fetching post-login Statsig bootstrap", ".abort("] },
    { "allOf": ["CodexStatsigProvider.async.identity"] },
    { "allOf": ["useStatsigInternalClientFactoryAsync=function(", ".initializeAsync().catch("] },
    { "allOf": ["review.fileSource.breadcrumb.ariaLabel", "currentCSSZoom", "\"--path-width\""] },
    { "allOf": ["tokenizeTimeLimit:0", "tokenizeMaxLineLength:", "cssVariablePrefix:"] },
    { "allOf": ["\"data-pierre-editor-surface\"", "disableWorkerPool:!0", ".fileOptions,diffStyle:", "useTokenTransformer:!"] },
    { "allOf": ["workspace-file-copy-contents", ".getQueryData(", ".FIVE_SECONDS", ".contents)"] },
    { "allOf": ["operationSource:\"turn_diff_analytics\"", "turn-diff-capture-start", "turn-diff-capture-complete", "visualizationSnapshot:"] },
    { "allOf": [".appServices.customAvatars.load()", "\"custom-avatars\""] },
    { "allOf": ["KO:()=>5e3", "tR:()=>25e3", "I2:()=>\"wsl\""] },
    { "allOf": ["chatgpt-work-flat-project-sidebar-mode-v2", "SIDEBAR_PROJECT_THREAD_ORDERS", "manualThreadIds:"] },
    { "allOf": ["bluetooth_signal_ready", "hands_free", "Microphone input ended"] },
    { "allOf": ["removeConversationBrowserStateIfEmpty(", "ownerRoutePathsByConversation.delete(", "browser-sidebar-destroy-webview"] },
    { "allOf": ["request-user-input-auto-resolution-changed", "request-user-input-auto-resolution-snapshot", ".requestId,resolutionState:"] },
    { "allOf": ["isComputerUseGateEnabled:", "areRequiredFeaturesEnabled:", "windows_computer_use"] },
    { "allOf": ["desktopApplication?.setFeatures(", "browserUseTinysky:", "nodeReplEnforceModelCheck:", "deferCuaTools:"] },
    { "allOf": ["\"lsp-configured-languages\"", ".configuredLanguageIds(", "\"login-required\""] },
    { "allOf": ["workedCompletedAtMs:", "finalAssistantStartedAtMs:", "\"worked-for\""] },
    { "allOf": ["{isTurnInProgress:", "assistantItem:", ".requestUserInputAsync"] },
    { "allOf": ["chatGptConversationQueryById$", "isTranscriptVisible:", "?.dismissCurrent()"] },
    { "allOf": ["routeBookmark:{scrollTop:", "?.hasSaved()", "data-content-search-unit-key", "threadScroll.restore"] },
    { "allOf": ["\"transcript.flushMeasuredHeights\"", "case\"latest-turn-follow-content\":", "new ResizeObserver("] },
    { "allOf": ["\"subscribe-live-query\"", "\"git-live-query-failed\"", "\"git-live-query-updated\""] },
    { "allOf": ["isWaitingForFallback:", "catalogDefaultModel:", "catalogModels:"] },
    { "allOf": ["defaultModel?.defaultReasoningEffort??\"medium\"", "supportedReasoningEfforts?.map(", "userSavedReasoningEffort:"] }
  ]/*end-codey-renderer-patch-rules*/;
  const jsRendererPatchRules = rendererPatchRules.filter((rule) => rule.kind !== "css");
  // 同一入口也负责远程宿主。沿用 Codex 获取客户端时的 hostId，不按 RPC 对象的身份推断。
  const hostedTurnCall = (host) => `("local"===${host}&&globalThis.__codeyModelWhitelistPatch?.hostedTurnCall||((t,m,...a)=>t[m](...a)))`;
  const hostedFollowUpSend = /(let (?<rpc>[$\w]+)=[$\w]+\.[\w$]+\([$\w]+,(?<host>[$\w]+)\),[^;]{1,120}?await \k<rpc>\.getFollowUpContext\([^;]{1,80};return [^;]{1,100}?await )\k<rpc>\.sendFollowUpMessage\((?=[$\w]+,\{\.\.\.[$\w]+,useUserMessageAdmission:)/g;
  const hostedFollowUpSendAnchor = /\.sendFollowUpMessage\([$A-Z_a-z][$\w]*,\{\.\.\.[$A-Z_a-z][$\w]*,useUserMessageAdmission:/;
  const hostedTurnStart = /(let (?<rpc>[$\w]+)=[$\w]+\.[\w$]+\([$\w]+,(?<host>[$\w]+)\),[^;]{1,120}?await \k<rpc>\.getFollowUpContext\([^;]{1,140};return await )\k<rpc>\.startTurn\((?=[$\w]+,\{\.\.\.(?<options>[$\w]+),context:\{\.\.\.\k<options>\.context,onRequestDispatched:)/g;
  const hostedTurnStartAnchor = /\.startTurn\([$A-Z_a-z][$\w]*,\{\.\.\.[$A-Z_a-z][$\w]*,context:\{\.\.\.[$A-Z_a-z][$\w]*\.context,onRequestDispatched:/;
  const patchComposerQuotaGates = (patched, source) => {
    if (
      source.includes("CodexComposerAdapter")
      && source.includes("let{agentMode:")
      && source.includes("resolvedHostId:")
      && source.includes("submitDisabledReasons:")
      && !source.includes("/*codey-local-quota-gate*/")
    ) {
      // 模型切换的 pending 状态和禁用原因共用一条声明。在 React 缓存比较前只清除
      // 已确认的额度原因，保留扩展、策略及其他发送限制。
      patched = replaceUniqueRendererGate(
        patched,
        /(?<prefix>\{activeMode:(?<mode>[$A-Z_a-z][$\w]*),modelSettings:[\s\S]{0,16000}?resolvedHostId:(?<host>[$A-Z_a-z][$\w]*),[\s\S]{0,16000}?)(?<reasons>let [$\w]+=[$\w]+\|\|(?<extension>[$\w]+)\?\.pending,[$\w]+=[$\w]+&&"caller-disabled",[$\w]+=\k<extension>\?\.disabledReason,[\s\S]{0,2400}?\[(?:(?:[$A-Z_a-z][$\w]*|![01]|null|void 0),)+(?<quota>[$A-Z_a-z][$\w]*)\]\.filter\(Boolean\)[\s\S]{0,8000}?submitDisabledReasons:[$A-Z_a-z][$\w]*,)/g,
        (...args) => {
          const { prefix, reasons, host, mode, quota } = args.at(-1);
          return `${prefix}/*codey-local-quota-gate*/globalThis.__codeyComposerQuotaReady??=!0;if(${quota}&&/^(?:reserve-limit|usage-limit)(?:,(?:reserve-limit|usage-limit))*$/.test(${quota})&&(()=>{try{return globalThis.__codeyQuotaUnlock?.allowsLocalSend?.({hostId:${host},model:${mode}?.settings?.model})===true}catch{return false}})())${quota}="";${reasons}`;
        },
        "local third-party composer quota",
      );
    }
    if (
      source.includes("providerUsageNotice:")
      && source.includes("imageGenerationLimit:null,onDismissImageGenerationLimit:null,rateLimit:")
      && source.includes("canShowUsageBanners:")
      && source.includes("lowerPriorityContent")
    ) {
      // 屏蔽输入框上方的官方额度预警、耗尽升级横幅及伴随弹出的重置购买弹窗，
      // 保留 lowerPriorityContent（安全提示等）与侧栏、设置页的官方额度数据。
      if (!source.includes("/*codey-composer-usage-banner-state*/")) {
        patched = replaceUniqueRendererGate(
          patched,
          /\{canShowUsageBanners:(?:![01]|[$A-Z_a-z][$\w]*),(imageGenerationLimit:null,onDismissImageGenerationLimit:null,rateLimit:)[$A-Z_a-z][$\w]*(,sendBlocked:[$A-Z_a-z][$\w]*\})/g,
          (_match, mid, suffix) =>
            `{/*codey-composer-usage-banner-state*/canShowUsageBanners:!1,${mid}null${suffix}`,
          "composer usage banner state",
        );
      }
      if (!source.includes("/*codey-composer-usage-banner-skip*/")) {
        patched = replaceUniqueRendererGate(
          patched,
          /(?<head>function [$A-Z_a-z][$\w]*\((?<props>[$A-Z_a-z][$\w]*)(?:,[$A-Z_a-z][$\w]*)?\)\{\s*(?:var [$\w,\s]+;\s*)?let\s+[^{;]{0,320}?\{(?=[^}]{0,340}?\bcanShowUsageBanners:(?<canShow>[$A-Z_a-z][$\w]*))(?=[^}]{0,340}?\bimageGenerationLimit:(?<imgLimit>[$A-Z_a-z][$\w]*))(?=[^}]{0,340}?\brateLimit:(?<rateLimit>[$A-Z_a-z][$\w]*))[^};]{1,360}\}=\k<props>[^;]{0,360};)(?=[\s\S]{0,3600}?lowerPriorityContent)/g,
          (...args) => {
            const { head, canShow, imgLimit, rateLimit } = args.at(-1);
            return `${head}/*codey-composer-usage-banner-skip*/${canShow}=!1,${imgLimit}=null,${rateLimit}=null;`;
          },
          "composer usage banner controller",
        );
      }
    }
    return patched;
  };

  const patchUnchangedMessageEditSubmit = (patched, source) => {
    const marker = "/*codey-allow-unchanged-message-edit*/";
    const name = "unchanged message edit submit";
    if (
      !source.includes("codex.userMessage.sendEditedMessage")
      || !source.includes("blocksSend")
      || !source.includes("isSendBlockedNow")
      || source.includes(marker)
      || activeRendererPatchFailures?.has(name)
    ) {
      return patched;
    }
    const disabledPattern = /(?<prefix>let |const |,)(?<notice>[$A-Z_a-z][$\w]*)=(?<controller>[$A-Z_a-z][$\w]*)\?\.notice,(?<disabled>[$A-Z_a-z][$\w]*)=(?<locked>[$A-Z_a-z][$\w]*)\|\|(?<unchanged>[$A-Z_a-z][$\w]*)\|\|\k<controller>\?\.blocksSend===(?<boolTrue>!0|true)\|\|!(?<history>[$A-Z_a-z][$\w]*)\.hasLatestTurn(?=[,;])/g;
    const canSubmitPattern = /(?<canSubmit>[$A-Z_a-z][$\w]*)=\(\)=>!(?<pending>[$A-Z_a-z][$\w]*)\(\)&&(?<available>[$A-Z_a-z][$\w]*)\(\)&&!(?<unchanged>[$A-Z_a-z][$\w]*)\(\)&&!(?<controller>[$A-Z_a-z][$\w]*)\?\.isSendBlockedNow\(\)(?=[,;)\n}])/g;
    const disabledMatches = [...patched.matchAll(disabledPattern)];
    const canSubmitMatches = [...patched.matchAll(canSubmitPattern)];
    if (disabledMatches.length !== 1 || canSubmitMatches.length !== 1) {
      return recordIncompatibleRendererGate(
        patched,
        name,
        `disabled=${disabledMatches.length},canSubmit=${canSubmitMatches.length}`,
      );
    }
    if (disabledMatches[0].groups.controller !== canSubmitMatches[0].groups.controller) {
      return recordIncompatibleRendererGate(
        patched,
        name,
        `controllerMismatch:${disabledMatches[0].groups.controller}!=${canSubmitMatches[0].groups.controller}`,
      );
    }
    const distance = Math.abs(canSubmitMatches[0].index - disabledMatches[0].index);
    if (distance > 4000) {
      return recordIncompatibleRendererGate(patched, name, `controllerDistance:${distance}>4000`);
    }
    const disabledReplacement = (...args) => {
      const { prefix, notice, controller, disabled, locked, boolTrue, history } = args.at(-1);
      return `${prefix}${notice}=${controller}?.notice,${disabled}=${locked}||${controller}?.blocksSend===${boolTrue}||!${history}.hasLatestTurn`;
    };
    const canSubmitReplacement = (...args) => {
      const { canSubmit, pending, available, controller } = args.at(-1);
      return `${canSubmit}=()=>!${pending}()&&${available}()&&!${controller}?.isSendBlockedNow()`;
    };
    return patched
      .replace(disabledPattern, (...args) => `${marker}${disabledReplacement(...args)}`)
      .replace(canSubmitPattern, canSubmitReplacement);
  };

  const patchPerformanceAndPrewarmGates = (patched, source) => {
    if (
      source.includes("CheckoutPersonalWebviewHost")
      && source.includes("isPrewarm:!0")
      && !source.includes("/*codey-personal-checkout-prewarm*/")
    ) {
      // 个人版定价与额度充值共用 CheckoutPersonalWebviewHost：
      // 仅在存在实际路由参数时启用宿主，并跳过伴随挂载的隐藏预热 webview。
      patched = replaceUniqueRendererGate(
        patched,
        /,([$A-Z_a-z][$\w]*)=null!=([$A-Z_a-z][$\w]*)\|\|[$A-Z_a-z][$\w]*\|\|[$A-Z_a-z][$\w]*;(?=return\s*[^;]{0,300}?\{chatGptOrigin:[$A-Z_a-z][$\w]*,enabled:\1,search:\2\})/g,
        (_match, enabled, search) => `,${enabled}=/*codey-personal-checkout-prewarm*/null!=${search};`,
        "personal checkout webview prewarm",
      );
      patched = replaceUniqueRendererGate(
        patched,
        /(\b[$A-Z_a-z][$\w]*=)\(0,[$A-Z_a-z][$\w]*\.jsx\)\([`"]div[`"],\{[`"]aria-hidden[`"]:!0,inert:!0,className:[`"]pointer-events-none invisible fixed inset-0[`"],children:\(0,[$A-Z_a-z][$\w]*\.jsx\)\([$A-Z_a-z][$\w]*,\{isPrewarm:!0,partition:[$A-Z_a-z][$\w]*,search:[$A-Z_a-z][$\w]*\}\)\}\)/g,
        (_match, assign) => `${assign}null`,
        "personal checkout prewarm element",
      );
    }
    if (
      source.includes("\"renderer_workload_snapshot\"")
      && source.includes(".collectAppStateSnapshot(")
      && !source.includes("/*codey-heartbeat-snapshot-skip*/")
    ) {
      // 主进程每 30 秒通过 RPC 请求 heartbeat 状态快照，并在收到字段后追加进程树采样与日志。
      // 仅对 heartbeat 返回空字段（主进程首行遇到 fields/workRoute 均为空时直接返回），
      // 保留人工诊断与反馈触发的状态快照。
      patched = replaceUniqueRendererGate(
        patched,
        /async collect\(([$A-Z_a-z][$\w]*),([$A-Z_a-z][$\w]*)\)\{(?=[\s\S]{0,1600}?\.collectAppStateSnapshot\(\1,\2\)[\s\S]{0,900}?"renderer_workload_snapshot")/g,
        (_match, hostArg, reasonArg) =>
          `async collect(${hostArg},${reasonArg}){/*codey-heartbeat-snapshot-skip*/if("heartbeat"===${reasonArg})return{fields:null,workRoute:null,breadcrumbId:""};`,
        "app state heartbeat snapshot",
      );
    }
    if (
      source.includes("activeInteractions=new Map") &&
      source.includes("beginCpuSampling") &&
      source.includes("this.heartbeatTimer=setInterval(")
    ) {
      // Codey launches app-server with analytics.enabled=false, so renderer
      // interaction telemetry is discarded after paying for main/renderer CPU
      // snapshots and a 1 Hz heartbeat. Preserve span lifecycle semantics while
      // removing only those two recurring/IPC costs.
      patched = replaceUniqueRendererGate(
        patched,
        /cpuSampling:"dropped"===[$A-Z_a-z][$\w]*\|\|!0===[$A-Z_a-z][$\w]*\.backfilled\?null:this\.beginCpuSampling\(\)/g,
        "cpuSampling:null",
        "interaction CPU sampling",
      );
      patched = replaceUniqueRendererGate(
        patched,
        /updateHeartbeat\([$A-Z_a-z][$\w]*\)\{[^}]*?null==this\.heartbeatTimer&&\(this\.heartbeatTimer=setInterval\(\(\)=>\{let ([$A-Z_a-z][$\w]*)=this\.now\(\),([$A-Z_a-z][$\w]*)=this\.wallNow\(\);for\(let ([$A-Z_a-z][$\w]*) of this\.activeInteractions\.values\(\)\)this\.recordHeartbeat\(\3,\1,\2\)\},[$\w.]+\)\)\}/g,
        "updateHeartbeat(){}",
        "interaction heartbeat",
      );
    }
    if (
      !source.includes("/*codey-pierre-pool-size*/")
      && source.includes("totalASTLRUCacheSize:")
      && source.includes("workerFactory:") && source.includes("poolSize:")
    ) {
      // 代码高亮与 diff 池收敛到单常驻 Web Worker 且限制 AST LRU 缓存容量，减少线程与内存占用。
      patched = replaceUniqueRendererGate(
        patched,
        /(\{workerFactory:[$\w]+,poolSize:)([1-9]\d*)(,totalASTLRUCacheSize:)(\d+)(?=[,}])/g,
        (match, prefix, size, mid, cache) => Number(size) === 1 && Number(cache) <= 32
          ? match : `${prefix}/*codey-pierre-pool-size*/1${mid}${Math.min(32, Number(cache))}`,
        "syntax highlight worker pool",
      );
    }
    if (
      !source.includes("/*codey-shiki-tokenize-time-limit*/")
      && source.includes("tokenizeTimeLimit:0")
      && source.includes("tokenizeMaxLineLength:")
      && source.includes("cssVariablePrefix:")
    ) {
      // 恢复 Shiki 单行语法高亮超时上限（250ms），避免超长单行或病理正则让 Worker 持续满载卡死（#55225）。
      patched = replaceUniqueRendererGate(
        patched,
        /(cssVariablePrefix:(?:\(0,[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*\)|[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*|[$A-Z_a-z][$\w]*)\("token"\),tokenizeMaxLineLength:[$A-Z_a-z][$\w]*,tokenizeTimeLimit:)0\b/g,
        (_match, prefix) => `${prefix}/*codey-shiki-tokenize-time-limit*/250`,
        "shiki tokenize time limit",
      );
    }
    if (
      !source.includes("/*codey-long-line-editor*/")
      && source.includes('"data-pierre-editor-surface"')
      && source.includes("disableWorkerPool:!0")
      && source.includes(".fileOptions,diffStyle:")
      && source.includes("useTokenTransformer:!")
    ) {
      // Pierre 编辑模式在主线程处理整行，分词上限按行数计算。超长首行改用纯文本横向滚动（#68919）。
      patched = replaceUniqueRendererGate(
        patched,
        /(options:\{\.\.\.[$\w]+,\.\.\.([$\w]+)\.fileOptions,)(?=diffStyle:"split"===[^;]{0,600}?useTokenTransformer:!(?<state>[$\w]+)\.isReadOnly\|\|"markdown"===[$\w]+&&\2\.fileOptions\.useTokenTransformer\})/g,
        (...args) => {
          const { state } = args.at(-1);
          const text = `${state}.file?.contents`;
          return `${args[1]}/*codey-long-line-editor*/...null==${state}.externalReview&&null==${state}.selectionReview&&${text}.length>=1048576&&!/[\\r\\n]/.test(${text}.slice(0,1048576))?{overflow:"scroll",tokenizeMaxLength:0}:null,`;
        },
        "large single-line file editor",
      );
    }
    if (source.includes("workspace-file-copy-contents") && !source.includes("/*codey-file-copy*/")) {
      // 聊天文件菜单与审查面板共用复制入口。云端分支已在此之前返回。
      patched = replaceUniqueRendererGate(
        patched,
        /(let (?<options>[$\w]+)=[$\w]+\.[$\w]+\(\{hostId:(?<host>[$\w]+),path:(?<path>[$\w]+)\}\),(?<cached>[$\w]+)=(?<client>[$\w]+)\.getQueryData\(\k<options>\.queryKey\);return )(?<copy>null!=\k<cached>\?(?<clipboard>[$\w]+)\.[$\w]+\(\k<cached>\.contents\):\k<clipboard>\.[$\w]+\(\k<client>\.fetchQuery\(\{\.\.\.\k<options>,gcTime:[$\w]+\.[$\w]+\.FIVE_SECONDS\}\)\.then\(\(\{contents:(?<text>[$\w]+)\}\)=>\k<text>\)\))/g,
        (...args) => {
          const { host, path, copy } = args.at(-1);
          return `${args[1]}/*codey-file-copy*/((__copy)=>"local"===(${host}??"local")&&globalThis.__codeySharedRuntime?.copyLocalFileContents?globalThis.__codeySharedRuntime.copyLocalFileContents(${path},__copy):__copy())(()=>${copy})`;
        },
        "local workspace file copy",
      );
    }
    if (
      !source.includes("/*codey-orbit-preload-skip*/")
      && source.includes("orbit-character-preloaded")
      && source.includes("allow-same-origin")
    ) {
      // Orbit 角色预热会挂载隐藏的 cross-origin-isolated iframe 拉起独立 WASM 线程，改为按需打开再加载。
      patched = replaceUniqueRendererGate(
        patched,
        /function ([$A-Z_a-z][$\w]*)\(\)\{let [$A-Z_a-z][$\w]*=(?:\(0,[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*\)|[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*)\(\);if\([`"]u[`"]<typeof document\|\|null==[$A-Z_a-z][$\w]*\|\|\([$A-Z_a-z][$\w]*\.prefetch\(\),[$A-Z_a-z][$\w]*\)\)return;[\s\S]{0,1200}?[`"]orbit-character-preloaded[`"]===[$A-Z_a-z][$\w]*\.data&&[$A-Z_a-z][$\w]*\(\)\},\{signal:[$A-Z_a-z][$\w]*\.signal\}\),window\.addEventListener\([`"]pagehide[`"],[$A-Z_a-z][$\w]*,\{once:!0,signal:[$A-Z_a-z][$\w]*\.signal\}\),document\.body\.append\([$A-Z_a-z][$\w]*\)\}/g,
        (_match, fnName) => `function ${fnName}(){/*codey-orbit-preload-skip*/}`,
        "orbit character preload iframe",
      );
    }
    if (
      !source.includes("/*codey-startup-prefetch-skip*/")
      && source.includes("\"general-settings\",\"appearance\",\"keyboard-shortcuts\"")
    ) {
      // 只短路启动时的预取分支，避免依赖其后动态分包列表的长度。
      patched = replaceUniqueRendererGate(
        patched,
        /(function [$\w]+\(\)\{)[$\w]+\.[\w$]+(?=\|\|\([$\w]+\.[\w$]+\.prefetch\(\),function\(\)\{for\(let [$\w]+ of\([^;{}]{0,800}"general-settings","appearance","keyboard-shortcuts"\]\)\))/g,
        (_, head) => `${head}/*codey-startup-prefetch-skip*/!0`,
        "startup secondary route prefetch",
      );
    }
    if (
      !source.includes("/*codey-orbit-nav-prefetch-skip*/")
      && source.includes("\"orbit.navigation\"")
      && source.includes(".prefetch()")
      && /[`"]general-settings[`"],[`"]appearance[`"],[`"]keyboard-shortcuts[`"]/.test(source)
    ) {
      // 启动阶段会为 orbit 导航额外预取多个分包与状态，改为进入页面时再按需拉取。
      patched = replaceUniqueRendererGate(
        patched,
        /(let ([$\w]+)=[^;{}]{1,100}\{name:"orbit\.navigation"\}\)\?\.isCapable;[$\w]+\[\d+\]!==\2\?\([$\w]+=\(\)=>\{)![$\w]+\.[\w$]+(?=&&\2&&\([$\w]+\.[\w$]+\.prefetch\(\),)/g,
        (_, head) => `${head}/*codey-orbit-nav-prefetch-skip*/!1`,
        "orbit navigation startup prefetch",
      );
    }
    if (
      !source.includes("/*codey-frame-gap-observer-skip*/")
      && source.includes("durationThreshold:16")
      && source.includes("PerformanceEventTiming")
      && source.includes("eventsSupported:")
    ) {
      // 交互卡顿采样器在每个交互期间维持全帧率 rAF 循环和 16ms 事件观察器；遥测已关闭，直接返回空句柄。
      patched = replaceUniqueRendererGate(
        patched,
        /Z:function\(([$A-Z_a-z][$\w]*)\)\{return 0===([$A-Z_a-z][$\w]*)\.size&&\([$A-Z_a-z][$\w]*=[$A-Z_a-z][$\w]*\([`"]event[`"],[$A-Z_a-z][$\w]*\),document\.addEventListener\([`"]visibilitychange[`"],[$A-Z_a-z][$\w]*\),[$A-Z_a-z][$\w]*\(\)\),\2\.add\(\1\),\{eventsSupported:null!=[$A-Z_a-z][$\w]*,stop:\(\)=>\{\2\.has\(\1\)&&\([\s\S]{0,240}?document\.removeEventListener\([`"]visibilitychange[`"],[$A-Z_a-z][$\w]*\),[$A-Z_a-z][$\w]*\(\)\)\)\}\}\}/g,
        "Z:function(){/*codey-frame-gap-observer-skip*/return{eventsSupported:!1,stop(){}}}",
        "frame gap event observer",
      );
    }
    if (
      !source.includes("/*codey-startup-event-observer-skip*/")
      && source.includes("durationThreshold:16")
      && source.includes("this.eventObserver=new PerformanceObserver")
    ) {
      // 启动阶段会创建 30 秒的 16ms 交互事件 PerformanceObserver 收集首屏遥测，停用观察器但保留启动完成流程。
      patched = replaceUniqueRendererGate(
        patched,
        /try\{[`"]u[`"]>typeof PerformanceObserver&&PerformanceObserver\.supportedEntryTypes\?\.includes\([`"]event[`"]\)&&\(this\.eventObserver=new PerformanceObserver\([$A-Z_a-z][$\w]*=>this\.addEvents\([$A-Z_a-z][$\w]*\.getEntries\(\)\)\),this\.eventObserver\.observe\(\{type:[`"]event[`"],buffered:!0,durationThreshold:16\}\),this\.interactions\.supported=!0\)\}catch\{this\.eventObserver\?\.disconnect\(\),this\.eventObserver=void 0\}/g,
        "/*codey-startup-event-observer-skip*/void 0;",
        "startup event observer",
      );
    }
    if (
      !source.includes("/*codey-hang-detect-skip*/")
      && source.includes("EventLoopBlockRenderer")
      && source.includes("rendererHangDetectionEnabled")
    ) {
      // 禁用渲染进程事件循环卡顿探测（每 500ms 发送 IPC 心跳并触发 V8 栈采样）。
      patched = replaceUniqueRendererGate(
        patched,
        /(\.setUser\([$\w]+\),)[$\w]+\.rendererHangDetectionEnabled(?=\)\{[\s\S]{0,320}?name:"EventLoopBlockRenderer")/g,
        (_, prefix) => `${prefix}/*codey-hang-detect-skip*/!1`,
        "renderer hang detection",
      );
    }
    if (
      !source.includes("/*codey-interaction-loaf-skip*/")
      && /ensureObserver\([`"]long-animation-frame[`"]\)/.test(source)
      && /ensureObserver\([`"]longtask[`"]\)/.test(source)
    ) {
      // 交互跟踪器每次启动都额外创建 longtask / LoAF PerformanceObserver 并缓存记录，直接返回不支持。
      patched = replaceUniqueRendererGate(
        patched,
        /ensureObserver\(([$A-Z_a-z][$\w]*)\)\{try\{if\(!this\.isSupported\(\1\)\)return!1\}catch\{return!1\}if\(null!=\([`"]longtask[`"]===\1\?this\.longTaskObserver:this\.longAnimationFrameObserver\)\)return!0;[\s\S]{0,400}?this\.longAnimationFrameObserver=[$A-Z_a-z][$\w]*,!0\}catch\{return!1\}\}/g,
        (_match, kind) => `ensureObserver(${kind}){/*codey-interaction-loaf-skip*/return!1}`,
        "interaction loaf observers",
      );
    }
    if (
      !source.includes("/*codey-pending-observations-sampler-skip*/")
      && source.includes("_pending_observations")
      && source.includes("pending_age_ms")
    ) {
      // 协同编辑观测跟踪器在存在未结束观测时会每 10s 轮询并绑定整组文档可见性监听，保留 ping 心跳，停用定时采样。
      patched = replaceUniqueRendererGate(
        patched,
        /1===([$A-Z_a-z][$\w]*)\.size&&\([$A-Z_a-z][$\w]*=setInterval\(\(\)=>\{for\(let [$A-Z_a-z][$\w]* of\[\.\.\.\1\]\)[$A-Z_a-z][$\w]*\.sample\(\)\},1e4\),[\s\S]{0,240}?window\.addEventListener\([`"]pagehide[`"],[$A-Z_a-z][$\w]*,!0\)\)/g,
        "/*codey-pending-observations-sampler-skip*/0",
        "codex pages pending observation sampler",
      );
    }
    // 总期限和单次请求位于不同函数。分别限制，原生超时更短时保留原值。
    if (source.includes("Reached the post-login Statsig bootstrap deadline")
      && source.includes(".abort(") && !source.includes("/*codey-statsig-bootstrap-deadline*/")) {
      patched = replaceUniqueRendererGate(
        patched,
        /(Error\("Reached the post-login Statsig bootstrap deadline"\)\)\)\},)(\d+(?:e\d+)?)(?=\))/g,
        (match, head, ms) => Number(ms) > 12000 ? `${head}/*codey-statsig-bootstrap-deadline*/12e3` : match,
        "statsig post-login bootstrap deadline",
      );
    }
    if (source.includes("Timed out while fetching post-login Statsig bootstrap")
      && source.includes(".abort(") && !source.includes("/*codey-statsig-bootstrap-attempt*/")) {
      patched = replaceUniqueRendererGate(
        patched,
        /(\.abort\(Error\("Timed out while fetching post-login Statsig bootstrap"\)\)\},)(\d+(?:e\d+)?)(?=\))/g,
        (match, head, ms) => Number(ms) > 8000 ? `${head}/*codey-statsig-bootstrap-attempt*/8e3` : match,
        "statsig post-login bootstrap attempt",
      );
    }
    if (
      !source.includes("/*codey-statsig-identity-nonblocking*/")
      && source.includes("CodexStatsigProvider.async.identity")
    ) {
      // 登录态 bootstrap 失败回退时只等本地令牌解析，不再串行阻塞等待同域名的远端账号检查。
      patched = replaceUniqueRendererGate(
        patched,
        /if\(([$A-Z_a-z][$\w]*)\|\|[$A-Z_a-z][$\w]*&&![$A-Z_a-z][$\w]*\)(?=\{let [$A-Z_a-z][$\w]*;return[^}]{0,260}?debugName:[`"]CodexStatsigProvider\.async\.identity[`"])/g,
        (_match, localAccountLoading) =>
          `if(${localAccountLoading}/*codey-statsig-identity-nonblocking*/)`,
        "statsig fallback identity non-blocking",
      );
    }
    if (
      !source.includes("/*codey-statsig-async-init-cap*/")
      && source.includes("useStatsigInternalClientFactoryAsync=function(")
      && source.includes(".initializeAsync().catch(")
    ) {
      // 回退或非登录态的异步客户端默认阻塞重试约 32s；超时后先以空评估置为 Ready 挂载界面，保留后台请求与自动刷新。
      patched = replaceUniqueRendererGate(
        patched,
        /(\buseStatsigInternalClientFactoryAsync=function\([$A-Z_a-z][$\w]*,[$A-Z_a-z][$\w]*\)\{let ([$A-Z_a-z][$\w]*)=\(0,[$A-Z_a-z][$\w]*\.useMemo\)\([\s\S]{0,240}?\[[$A-Z_a-z][$\w]*,([$A-Z_a-z][$\w]*)\]=\(0,[$A-Z_a-z][$\w]*\.useState\)\([`"]Ready[`"]!==\2\.loadingStatus\);return\(0,[$A-Z_a-z][$\w]*\.useMemo\)\(\(\)=>\{)[`"]Ready[`"]!==\2\.loadingStatus&&\2\.initializeAsync\(\)\.catch\(([$A-Z_a-z][$\w]*\.Log\.error)\)\.finally\(\(\)=>\3\(!1\)\)(\},\[\]\),\{client:\2,isLoading:[$A-Z_a-z][$\w]*\}\})/g,
        (_match, prefix, clientName, setLoadingName, logErrorExpr, suffix) =>
          `${prefix}"Ready"!==${clientName}.loadingStatus&&(()=>{/*codey-statsig-async-init-cap*/let __codeyDone=!1,__codeyFinish=()=>{__codeyDone||(__codeyDone=!0,clearTimeout(__codeyTimer),"Loading"===${clientName}.loadingStatus&&typeof ${clientName}._finalizeUpdate==="function"&&${clientName}._finalizeUpdate(null),${setLoadingName}(!1))},__codeyTimer=setTimeout(__codeyFinish,3000);${clientName}.initializeAsync().catch(${logErrorExpr}).finally(__codeyFinish)})()${suffix}`,
        "statsig async client init cap",
      );
    }
    if (
      !source.includes("/*codey-breadcrumb-subpixel-guard*/")
      && source.includes("review.fileSource.breadcrumb.ariaLabel")
      && source.includes("currentCSSZoom")
      && source.includes("\"--path-width\"")
    ) {
      // 文件预览面包屑增加 0.5px 亚像素溢出容差，防止 ResizeObserver 在临界宽度振荡（#62669）。
      patched = replaceUniqueRendererGate(
        patched,
        /,(?<collapsed>[$A-Z_a-z][$\w]*)=(?<avail>[$A-Z_a-z][$\w]*)\+\.01<(?<total>[$A-Z_a-z][$\w]*),(?<empty>[$A-Z_a-z][$\w]*)=\k<avail>\+\.01<Math\.min\(\k<total>,(?<rootCol>[$A-Z_a-z][$\w]*)\),(?<sep>[$A-Z_a-z][$\w]*)=\k<collapsed>&&\k<avail>\+\.01>=Math\.min\([$\w]+,\k<rootCol>\)\+[$\w]+(?=,[\s\S]{0,420}?\.style\.getPropertyValue\("--path-width"\))/g,
        (...args) => {
          const [full] = args;
          const { collapsed, avail, total } = args.at(-1);
          return full.replace(
            `,${collapsed}=${avail}+.01<${total},`,
            `,${collapsed}=/*codey-breadcrumb-subpixel-guard*/${avail}+.5<${total},`,
          );
        },
        "file breadcrumb resize observer guard",
      );
    }
    if (
      !source.includes("/*codey-turn-diff-analytics-skip*/")
      && source.includes("operationSource:\"turn_diff_analytics\"")
      && source.includes("turn-diff-capture-start")
      && source.includes("turn-diff-capture-complete")
      && source.includes("visualizationSnapshot:")
    ) {
      // 在遥测入口关闭采集，避免查询会话、保存 Git 快照和扫描可视化文件。手动审查使用独立流程（#54955）。
      patched = replaceUniqueRendererGate(
        patched,
        /(\.getTurnDiffContext,(?<active>[$\w]+)=!0,[$\w]+=new Map,[^;{}]{0,120}?=\(\)=>\{if\()!\k<active>(?=\|\|![$\w]+\(\)\|\|"last-turn-only"===[^;]{1,100}return null;let [$\w]+=[^;]{1,120},"turn_diff"\);[^{}]{1,140}\},[\s\S]{1,600}?method:"turn-diff-capture-complete",params:\{[^{}]*operationSource:"turn_diff_analytics")/g,
        (_match, head) => `${head}/*codey-turn-diff-analytics-skip*/!0`,
        "turn diff analytics eligibility",
      );
    }
    if (
      !source.includes("/*codey-custom-avatars-slim-skip*/")
      && source.includes(".appServices.customAvatars.load()")
      && source.includes("\"custom-avatars\"")
    ) {
      // 宠物精简开启时短路 customAvatars.load()，避免解码超大自定义精灵图导致开屏 512MiB RPC 卡死（#61498）。
      patched = replaceUniqueRendererGate(
        patched,
        /(\{queryKey:[$A-Z_a-z][$\w]*,queryFn:\(\)=>)(?<call>[$A-Z_a-z][$\w]*\.appServices\.customAvatars\.load\(\))(?=,enabled:!0,networkMode:"always")/g,
        (_match, prefix, call) =>
          `${prefix}/*codey-custom-avatars-slim-skip*/(globalThis.__codeyPetControlShield?.enabled?Promise.resolve({avatarDirectory:null,avatars:[]}):${call})`,
        "custom avatars slim short-circuit",
      );
    }
    if (
      !source.includes("/*codey-paste-attachment-threshold*/")
      && source.includes("KO:()=>5e3")
      && source.includes("tR:()=>25e3")
    ) {
      // 将粘贴文本自动转 .txt/.md 附件的阈值从 5,000 字提升至 500,000 字（#25144）。
      patched = replaceUniqueRendererGate(
        patched,
        /\bKO:\(\)=>5e3\b/g,
        "KO:()=>/*codey-paste-attachment-threshold*/5e5",
        "paste attachment character threshold",
      );
    }
    if (
      !source.includes("/*codey-project-groups-updated-sort*/")
      && source.includes("chatgpt-work-flat-project-sidebar-mode-v2")
      && source.includes("SIDEBAR_PROJECT_THREAD_ORDERS")
      && source.includes("manualThreadIds:")
    ) {
      // 侧边栏切换为按最近更新排序（updated_at）时，同步按组内最新会话时间排列未固定项目组（#31836）。
      patched = replaceUniqueRendererGate(
        patched,
        /(?<helperHead>(?:,|let |const )(?<helper>[$A-Z_a-z][$\w]*)=[$A-Z_a-z][$\w]*=>\(function\(\{getRecencyAt:[$A-Z_a-z][$\w]*,items:[$A-Z_a-z][$\w]*,manualThreadIds:[$A-Z_a-z][$\w]*,sortMode:[$A-Z_a-z][$\w]*\}\)[\s\S]{0,240}?\)\(\{getRecencyAt:(?<recency>[$A-Z_a-z][$\w]*),items:[\s\S]{0,1600}?,sortMode:(?<sortMode>[$A-Z_a-z][$\w]*)\}\),(?<outGroups>[$A-Z_a-z][$\w]*)=)(?<groupsExpr>[$A-Z_a-z][$\w]*\.map\((?<item>[$A-Z_a-z][$\w]*)=>\{let (?<sorted>[$A-Z_a-z][$\w]*)=(?:\(0,[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*\)|[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*)\(\k<item>\.threadKeys,\k<helper>\(\k<item>\)\);return \k<sorted>===\k<item>\.threadKeys\?\k<item>:\{\.\.\.\k<item>,threadKeys:\k<sorted>\}\}\))(?=[,;])/g,
        (...args) => {
          const { helperHead, recency, sortMode, groupsExpr } = args.at(-1);
          return `${helperHead}((__codeyGroups)=>/*codey-project-groups-updated-sort*/"updated_at"===${sortMode}?__codeyGroups.map((__g,__i)=>({__g,__i,__r:__g.threadKeys.length>0?${recency}(__g.threadKeys[0]):-1/0})).sort((__a,__b)=>__b.__r-__a.__r||__a.__i-__b.__i).map(__e=>__e.__g):__codeyGroups)(${groupsExpr})`;
        },
        "sidebar project groups updated_at sort",
      );
    }
    if (
      !source.includes("/*codey-bluetooth-clock-stopped-guard*/")
      && source.includes("bluetooth_signal_ready")
      && source.includes("hands_free")
      && source.includes("Microphone input ended")
    ) {
      // AirPods 等蓝牙麦克风已持续产出有效非静音 PCM 帧（E>=3）但 CoreAudio 时钟回报 stopped/unavailable 时立即放行，避免 10s 误超时（#63267）。
      patched = replaceUniqueRendererGate(
        patched,
        /(?<head>if\([$A-Z_a-z][$\w]*=[$A-Z_a-z][$\w]*,[$A-Z_a-z][$\w]*=[$A-Z_a-z][$\w]*,(?<ready>[$A-Z_a-z][$\w]*)=!1,null!=[$A-Z_a-z][$\w]*\)\{[\s\S]{0,240}?)(?<stable>[$A-Z_a-z][$\w]*)=(?<prev>[$A-Z_a-z][$\w]*)===(?<curr>[$A-Z_a-z][$\w]*)&&\("running"===\k<curr>\|\|"hands_free"===\k<curr>\)(?<mid>;\k<ready>=\k<stable>&&(?<streak>[$A-Z_a-z][$\w]*)>=3\|\|"number"==typeof \k<prev>&&"number"==typeof \k<curr>&&\k<curr>>\k<prev>[\s\S]{0,180}?else \k<ready>=!1\})/g,
        (...args) => {
          const { head, ready, stable, prev, curr, mid, streak } = args.at(-1);
          return `${head}${stable}=/*codey-bluetooth-clock-stopped-guard*/${prev}===${curr}&&(null===${curr}||"unavailable"===${curr}||"running"===${curr}||"hands_free"===${curr})${mid}else ${ready}=${streak}>=3;`;
        },
        "bluetooth dictation clock stopped fallback",
      );
    }
    if (
      !source.includes("/*codey-lsp-durable-host-skip*/")
      && source.includes("\"lsp-configured-languages\"")
      && source.includes(".configuredLanguageIds(")
      && source.includes("\"login-required\"")
    ) {
      // durable 宿主未连接时跳过 LSP 语言探测且不订阅 disconnectCount$，既阻断未登录/离线重连风暴，又保留已连接云端宿主的语言列表（#65144）。
      patched = replaceUniqueRendererGate(
        patched,
        /(?<head>!(?<isDurable>(?:\(0,[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*\)|[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*))\([$A-Z_a-z][$\w]*\)&&[$A-Z_a-z][$\w]*\([$\w.]+\.error\$\)\?\.code==="login-required"&&null!=[$A-Z_a-z][$\w]*\([$\w.]+\.appServerVersion\$\)\}\),[$A-Z_a-z][$\w]*=(?:\(0,[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*\)|[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*)\([$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*,\((?<host>[$A-Z_a-z][$\w]*),\{get:(?<get>[$A-Z_a-z][$\w]*)\}\)=>\{let (?<lspVar>[$A-Z_a-z][$\w]*)=[$A-Z_a-z][$\w]*\.appServices\?\.lsp,(?<connVar>[$A-Z_a-z][$\w]*)=\k<get>\([$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*,\k<host>\)),(?=(?<stateKey>[$A-Z_a-z][$\w]*)=\k<get>\((?<readyAtom>[$A-Z_a-z][$\w]*),\k<host>\)\?\{connected:\k<get>\(\k<connVar>\.revision\$\)\}:\{offline:\k<get>\(\k<connVar>\.disconnectCount\$\)\};return\{queryKey:\["lsp-configured-languages",\k<host>,\k<stateKey>\],queryFn:null==\k<lspVar>\?(?<skipToken>[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*):\(\)=>\k<lspVar>\.configuredLanguageIds\(\k<host>\),)/g,
        (...args) => {
          const { head, isDurable, host, get, lspVar, readyAtom, skipToken } = args.at(-1);
          return `${head};/*codey-lsp-durable-host-skip*/if(!${get}(${readyAtom},${host})&&${isDurable}(${host}))return{queryKey:["lsp-configured-languages",${host},"offline"],queryFn:null==${lspVar}?${skipToken}:()=>[],staleTime:1/0};let `;
        },
        "durable host lsp configured languages skip",
      );
    }
    if (
      !source.includes("/*codey-inprogress-null-phase-worked-guard*/")
      && source.includes("workedCompletedAtMs:")
      && source.includes("finalAssistantStartedAtMs:")
      && source.includes("\"worked-for\"")
    ) {
      // 回合进行中不对缺少 phase 标记的自定义模型流式消息提前插入 worked-for 分隔，避免每次工具调用前折叠闪烁（#65908）。
      patched = replaceUniqueRendererGate(
        patched,
        /(if\("in_progress"===[$A-Z_a-z][$\w]*\)\{[\s\S]{0,260}?"final_answer"===(?<msg>[$A-Z_a-z][$\w]*)\.phase)\|\|[$A-Z_a-z][$\w]*===[$A-Z_a-z][$\w]*\.length-1&&null==\k<msg>\.phase&&!(?:\(0,[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*\)|[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*)\(\k<msg>\)(?=\)\)return [$A-Z_a-z][$\w]*;return [$A-Z_a-z][$\w]*\.length\})/g,
        (_match, prefix) => `${prefix}/*codey-inprogress-null-phase-worked-guard*/`,
        "in-progress null-phase worked-for guard",
      );
    }
    if (
      !source.includes("/*codey-inprogress-null-phase-collapse-guard*/")
      && source.includes("{isTurnInProgress:")
      && source.includes("assistantItem:")
      && source.includes(".requestUserInputAsync")
    ) {
      // 回合进行中禁止将缺少 phase 标记的流式消息提前判定为最终回答完成折叠，回合结束后照常折叠（#65908）。
      patched = replaceUniqueRendererGate(
        patched,
        /(\(\{isTurnInProgress:(?<isInProgress>[$\w]+),assistantItem:(?<lastMsg>[$\w]+),[^{};]{0,480}\}\),[^;]{0,200}?\{agentActivityItems:[$\w]+,workedForItem:[$\w]+\}=\((?<show>[$\w]+)=[^,;]{0,120}?\([$\w]+\|\|)(?<nullBranch>[$\w]+&&null==\k<lastMsg>\.phase&&"async"!==\k<lastMsg>\.delivery&&null==\k<lastMsg>\.requestUserInputAsync)(?=\),[^,;]{0,120}?\(!\k<isInProgress>\|\|[$\w]+\|\|\k<show>\))/g,
        (...args) => {
          const [, prefix] = args;
          const { nullBranch, isInProgress } = args.at(-1);
          return `${prefix}/*codey-inprogress-null-phase-collapse-guard*/!${isInProgress}&&${nullBranch}`;
        },
        "in-progress null-phase collapse guard",
      );
    }
    if (
      !source.includes("/*codey-active-chat-mark-read*/")
      && source.includes("chatGptConversationQueryById$")
      && source.includes("isTranscriptVisible:")
      && source.includes("?.dismissCurrent()")
    ) {
      // 前台当前会话收到回复或异步状态变更为未读时持续清除已读状态与 Dock 角标，避免一次性布尔锁死（#66663）。
      patched = replaceUniqueRendererGate(
        patched,
        /(?<prefix>\b(?:let|const|var) [$A-Z_a-z][$\w]*=Symbol\("pin and history disagree"\)[\s\S]{0,420}?\.current_node\?\?[$A-Z_a-z][$\w]*\((?<stateMod>[$A-Z_a-z][$\w]*)\.(?<nodeProp>[$A-Z_a-z][$\w]*),[$A-Z_a-z][$\w]*\)[\s\S]{0,620}?\.async_status!==(?<unreadConst>[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*\.UNREAD)\|\|[$A-Z_a-z][$\w]*\.history_revision!==[$A-Z_a-z][$\w]*\)return [$A-Z_a-z][$\w]*;let [$A-Z_a-z][$\w]*=[$A-Z_a-z][$\w]*\(\k<stateMod>\.(?<asyncProp>[$A-Z_a-z][$\w]*),[$A-Z_a-z][$\w]*\);[\s\S]{0,1600}?if\((?:\([0-9]+,\k<stateMod>\.[$A-Z_a-z][$\w]*\)|\k<stateMod>\.[$A-Z_a-z][$\w]*)\((?<scope>[$A-Z_a-z][$\w]*),(?<convId>[$A-Z_a-z][$\w]*),(?<focused>[$A-Z_a-z][$\w]*)\),!\k<focused>\)return;)let (?<latch>[$A-Z_a-z][$\w]*)=!1;return \k<scope>\.watch\([$A-Z_a-z][$\w]*=>\{let\{get:(?<get>[$A-Z_a-z][$\w]*)\}=[$A-Z_a-z][$\w]*;if\(\k<latch>\)return;let (?<serverId>[$A-Z_a-z][$\w]*)=\k<get>\(\k<stateMod>\.(?<serverIdProp>[$A-Z_a-z][$\w]*),\k<convId>\);null!=\k<serverId>&&"tpp"!==\k<get>\(\k<stateMod>\.(?<originProp>[$A-Z_a-z][$\w]*),\k<convId>\)&&null!=\k<get>\((?<queryMod>[$A-Z_a-z][$\w]*)\.chatGptConversationQueryById\$,\k<serverId>\)\.data&&\(\k<latch>=!0,null==\k<scope>\.get\((?<manualUnread>[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*),\k<convId>\)&&(?<markRead>(?:\(0,[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*\)|[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*))\(\k<scope>,\k<serverId>\)\.catch\(\(\)=>\{\k<latch>=!1\}\)\)\}\)/g,
        (...args) => {
          const { prefix, stateMod, nodeProp, unreadConst, asyncProp, scope, convId, latch, get, serverId, serverIdProp, originProp, queryMod, manualUnread, markRead } = args.at(-1);
          // 组件内的局部变量可能与模块同名。在模块作用域定义判断函数，等会话打开后再读取枚举。
          return `/*codey-active-chat-mark-read*/const __codeyIsUnread=__status=>__status===${unreadConst};`
            + `${prefix}let ${latch}=!1,__codeyReadKey;return ${scope}.watch(__e=>{let{get:${get}}=__e,__qId=${get}(${stateMod}.${serverIdProp},${convId}),__qData=null==__qId?null:${get}(${queryMod}.chatGptConversationQueryById$,__qId).data,`
            + `__u=__codeyIsUnread(${get}(${stateMod}.${asyncProp},${convId}))||__codeyIsUnread(__qData?.async_status),`
            + `__node=${get}(${stateMod}.${nodeProp},${convId})??__qData?.current_node;if(${latch}||null!=${get}(${manualUnread},${convId}))return;let ${serverId}=__qId;if("tpp"===${get}(${stateMod}.${originProp},${convId})){if(__u){let __tk=\`tpp:\${${serverId}??${convId}}:\${__node??""}:1\`;__tk!==__codeyReadKey&&(__codeyReadKey=__tk,${latch}=!0,${markRead}(${scope},${convId}).then(()=>{__codeyReadKey=void 0}).catch(()=>{}).finally(()=>{${latch}=!1}))}return}if(null!=__qData){let __k=\`\${${serverId}}:\${__node??""}:\${__u?1:0}\`;__k!==__codeyReadKey&&(__codeyReadKey=__k,${latch}=!0,${markRead}(${scope},${serverId}).then(()=>{__u&&(__codeyReadKey=\`\${${serverId}}:\${__node??""}:0\`)}).catch(()=>{}).finally(()=>{${latch}=!1}))}})`;
        },
        "active conversation mark-read guard",
      );
    }
    if (
      !source.includes("/*codey-browser-sidebar-dispose*/")
      && source.includes("removeConversationBrowserStateIfEmpty(")
      && source.includes("ownerRoutePathsByConversation.delete(")
      && source.includes("browser-sidebar-destroy-webview")
    ) {
      // 导出渲染侧浏览器边栏会话清理入口，供会话删除时同步销毁标签与媒体状态（#61121）。
      patched = replaceUniqueRendererGate(
        patched,
        /\.subscribe\("browser-sidebar-destroy-webview",/g,
        '.subscribe((/*codey-browser-sidebar-dispose*/globalThis.__codeyDisposeBrowserSidebarConversation=__id=>{this.removeConversationTabs(__id),this.emitMediaChange()},"browser-sidebar-destroy-webview"),',
        "browser sidebar conversation disposer export",
      );
    }
    if (
      !source.includes("/*codey-user-input-auto-resolve-disable*/")
      && source.includes("request-user-input-auto-resolution-changed")
      && source.includes("request-user-input-auto-resolution-snapshot")
      && source.includes(".requestId,resolutionState:")
    ) {
      // 快照和增量都经同一状态写入点。按会话中的请求 ID 去重，由宿主回传实际倒计时状态。
      // 普通问题可以暂停，带明确时限的 MCP 请求只会重新计时，不能把后者显示成已暂停。
      patched = replaceUniqueRendererGate(
        patched,
        /(let (?<key>[$\w]+)=\{conversationId:(?<change>[$\w]+)\.conversationId,hostId:[$\w]+\};switch\(\k<change>\.kind\)\{case"removed":\{let [$\w]+=(?<store>[$\w]+)\.get\((?<atom>[$\w]+),\k<key>\);[^{}]{1,160}\}case"updated":)(?<write>\k<store>\.set\(\k<atom>,\k<key>,\{requestId:\k<change>\.requestId,resolutionState:\k<change>\.resolutionState\}\))/g,
        (...args) => {
          const [, head] = args;
          const { key, change, store, atom, write } = args.at(-1);
          return `${head}{/*codey-user-input-auto-resolve-disable*/let __first=${store}.get(${atom},${key})?.requestId!==${change}.requestId;${write};if(__first&&"snoozed"!==${change}.resolutionState.status)globalThis.__codeyAppServices?.requestUserInputAutoResolution?.snooze({...${key},requestId:${change}.requestId})?.[Symbol.dispose]()}`;
        },
        "user input auto resolution snooze",
      );
    }
    if (
      !source.includes("/*codey-reading-paragraph*/")
      && source.includes("routeBookmark:{scrollTop:")
      && source.includes("?.hasSaved()")
      && source.includes("data-content-search-unit-key")
      && source.includes("threadScroll.restore")
    ) {
      // 文件或浏览器标签页改变宽度后，消息顶部不再代表正在阅读的段落（#69033、#68054）。
      // 只扩展离开页面时保存的书签，复用原有测量值，不保留节点和正文。两端必须同时匹配。
      const saved = replaceUniqueRendererGate(
        patched,
        /(\?\.hasSaved\(\)\|\|0===[$\w]+\.clientHeight\?null:\{passage:[$\w]+\?null:)([$\w]+\([$\w]+,[$\w]+\))(?=\}\})/g,
        (_match, head, call) => `${head}/*codey-reading-paragraph*/(passage=>{
          const element=passage.element,message=passage.routeBookmark.message;
          if(message&&element?.localName==="p"){
            const unit=element.closest("[data-content-search-unit-key]");
            const index=Array.prototype.indexOf.call(unit.getElementsByTagName("p"),element);
            if(index>=0)message.codeyParagraph={index,length:element.textContent.length,offset:passage.viewportOffsetPx};
          }
          return passage;
        })(${call})`,
        "save reading paragraph",
      );
      if (saved !== patched) {
        const restored = replaceUniqueRendererGate(
          saved,
          /(let\{message:(?<message>[$\w]+),scrollTop:[$\w]+\}=(?<passage>[$\w]+)\.routeBookmark,(?<unit>[$\w]+)=\k<message>&&[$\w]+\.querySelector\([^;]{1,140}\);if\(null==\k<unit>\|\|null==\k<message>\)return [^;]{1,100};\k<passage>\.element=\k<unit>,\k<passage>\.viewportOffsetPx=\k<message>\.viewportOffsetPx)(?=\})/g,
          (original, _head, message, passage, unit) => `${original};{
            const saved=${message}.codeyParagraph;
            if(saved){
              const paragraph=${unit}.getElementsByTagName("p")[saved.index];
              if(paragraph?.textContent.length===saved.length){
                ${passage}.element=paragraph;
                ${passage}.viewportOffsetPx=saved.offset;
              }
            }
          }`,
          "restore reading paragraph",
        );
        if (restored !== saved) patched = restored;
      }
    }
    if (
      !source.includes("/*codey-virtual-turn-ro-raf*/")
      && source.includes("\"transcript.flushMeasuredHeights\"")
      && source.includes("case\"latest-turn-follow-content\":")
      && source.includes("new ResizeObserver(")
    ) {
      // 虚拟消息列表的 ResizeObserver 回调同步改写祖先高度并触发 flushSync，按 target 合并到下一帧 rAF，
      // 消除流式输出与窗口缩窄时的大量 ResizeObserver loop 全局报错及布局抖动（#67514 / #67738 / #57062）。
      patched = replaceUniqueRendererGate(
        patched,
        /(if\(null!=(?<ref>[$A-Z_a-z][$\w]*)\.current\)return \k<ref>\.current;let (?<ro>[$A-Z_a-z][$\w]*)=)new ResizeObserver\((?<cb>[$A-Z_a-z][$\w]*)\)(;return \k<ref>\.current=\k<ro>,\k<ro>)/g,
        (...args) => {
          const [, prefix, , , , suffix] = args;
          const { cb } = args.at(-1);
          return `${prefix}/*codey-virtual-turn-ro-raf*/(()=>{let __q=new Map,__f=0,__w,__r=new ResizeObserver(__es=>{for(let __e of __es)__q.set(__e.target,__e);0===__f&&(__f=requestAnimationFrame(()=>{__f=0;if(0===__q.size)return;let __b=[...__q.values()];__q.clear(),${cb}(__b,__w)}))});return __w={observe:(__t,__o)=>__r.observe(__t,__o),unobserve:__t=>{__q.delete(__t),__r.unobserve(__t)},disconnect:()=>{0!==__f&&(cancelAnimationFrame(__f),__f=0),__q.clear(),__r.disconnect()},takeRecords:()=>__r.takeRecords()}})()${suffix}`;
        },
        "virtualized turn resize observer raf",
      );
    }
    if (
      source.includes("\"subscribe-live-query\"")
      && source.includes("\"git-live-query-failed\"")
      && source.includes("\"git-live-query-updated\"")
    ) {
      // 外部删除已挂载 Git worktree/目录时，subscribe-live-query 与 git-live-query-failed 会以 1s 与高频 fetch
      // 死循环刷出上万条 spawn_failed 报错；引入连续失败指数退避并在连续失败时失效对应 root 的 git metadata（#67317）。
      if (!patched.includes("/*codey-git-live-query-updated*/")) {
        patched = replaceUniqueRendererGate(
          patched,
          /(subscribe\("git-live-query-updated",(?<ev>[$A-Z_a-z][$\w]*)=>\{let (?<subEntry>[$A-Z_a-z][$\w]*)=[$A-Z_a-z][$\w]*\.get\(\k<ev>\.subscriptionId\);if\(null!=\k<subEntry>&&\k<subEntry>\.metadata\.query\.method===\k<ev>\.method&&!\(\k<ev>\.generation<\k<subEntry>\.generation\)\)\{)/g,
          (...args) => {
            const [, prefix] = args;
            const { subEntry } = args.at(-1);
            return `${prefix}/*codey-git-live-query-updated*/${subEntry}.__codeyGitFailures=0;`;
          },
          "git live query updated reset failures",
        );
      }
      if (!patched.includes("/*codey-git-live-query-storm-guard*/")) {
        patched = replaceUniqueRendererGate(
          patched,
          /(?<head>function [$A-Z_a-z][$\w]*\((?<err>[$A-Z_a-z][$\w]*)\)\{if\((?<abort>[$A-Z_a-z][$\w]*)\.signal\.aborted\|\|(?<entry>[$A-Z_a-z][$\w]*)\.abortController!==\k<abort>\|\|[$A-Z_a-z][$\w]*\.get\([$A-Z_a-z][$\w]*\)!==\k<entry>\|\|null!=\k<entry>\.retryTimer\)return;let (?<isDisc>[$A-Z_a-z][$\w]*)=(?:\(0,[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*\)|[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*)\(\k<err>\);)(?<bodyHead>\k<entry>\.retryTimer=setTimeout\(\(\)=>\{[\s\S]{0,360}?\},)\k<isDisc>\?(?<discMs>[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*):1e3\),\k<isDisc>&&"review-summary"!==\k<entry>\.metadata\.query\.method\?(?<idleFn>[$A-Z_a-z][$\w]*)\(\k<entry>\):(?<inv>(?<qc>[$A-Z_a-z][$\w]*)\.invalidateQueries\(\{exact:!0,queryKey:\k<entry>\.query\.queryKey\}\))(?<tail>\}\k<entry>\.abortController=\k<abort>,)/g,
          (...args) => {
            const { head, entry, isDisc, bodyHead, discMs, idleFn, inv, qc, tail } = args.at(-1);
            return `${head}/*codey-git-live-query-storm-guard*/let __cf=${isDisc}?0:(${entry}.__codeyGitFailures=(${entry}.__codeyGitFailures??0)+1);${bodyHead}${isDisc}?${discMs}:Math.min(6e4,1e3*2**Math.min(6,__cf-1))),${isDisc}?("review-summary"!==${entry}.metadata.query.method?${idleFn}(${entry}):${inv}):(__cf>=2?(2===__cf&&${qc}.invalidateQueries({queryKey:["git","metadata",${entry}.metadata.hostConfig.id],predicate:__q=>__q.state.data?.root===${entry}.metadata.root}),"review-summary"!==${entry}.metadata.query.method&&${idleFn}(${entry})):${inv})${tail}${entry}.__codeyQc=${qc},`;
          },
          "git live query retry backoff",
        );
      }
      if (!patched.includes("/*codey-git-live-query-failed*/")) {
        patched = replaceUniqueRendererGate(
          patched,
          /(subscribe\("git-live-query-failed",(?<fev>[$A-Z_a-z][$\w]*)=>\{let (?<fEntry>[$A-Z_a-z][$\w]*)=[$A-Z_a-z][$\w]*\.get\(\k<fev>\.subscriptionId\);if\(null==\k<fEntry>\|\|\k<fev>\.generation<\k<fEntry>\.generation\)return;\k<fEntry>\.generation=\k<fev>\.generation,"complete"!==\k<fEntry>\.phase&&\(\k<fEntry>\.phase="failed"\);let\{query:(?<fQuery>[$A-Z_a-z][$\w]*)\}=\k<fEntry>;)(?=if\(\k<fQuery>\.invalidate\(\),!\k<fQuery>\.isActive\(\)\|\|\k<fQuery>\.isStatic\(\)\)return;let [$A-Z_a-z][$\w]*=\k<fQuery>\.fetch\()/g,
          (...args) => {
            const [, prefix] = args;
            const { fEntry, fQuery } = args.at(-1);
            return `${prefix}/*codey-git-live-query-failed*/let __cf=${fEntry}.__codeyGitFailures=(${fEntry}.__codeyGitFailures??0)+1;if(__cf>1){2===__cf&&${fEntry}.__codeyQc?.invalidateQueries({queryKey:["git","metadata",${fEntry}.metadata.hostConfig.id],predicate:__q=>__q.state.data?.root===${fEntry}.metadata.root});${fQuery}.invalidate();return}`;
          },
          "git live query failed storm guard",
        );
      }
    }
    return patched;
  };
  const patchCodexRendererAsset = (source, requestUrl, outcome) => {
    if (!jsRendererPatchRules.some((rule) => rule.allOf.every((anchor) => source.includes(anchor)))) {
      return source;
    }
    const previousRendererPatchFailures = activeRendererPatchFailures;
    // 正常资源无需逐字符计算指纹。只在首次失配和同一地址重试时判别源码。
    const cached = rendererPatchFailuresByUrl.get(requestUrl);
    const fingerprint = cached && rendererPatchSourceFingerprint(source);
    const failures = cached && cached.fingerprint === fingerprint ? cached.failures : new Set();
    if (cached) rendererPatchFailuresByUrl.delete(requestUrl);
    if (outcome) outcome.cachedFailures = failures.size;
    activeRendererPatchFailures = failures;
    try {
    let patched = source;
    if (source.includes("isNewThreadDraft:")
      && source.includes("modelSettingsPersistAsDefault:")
      && source.includes("userSavedReasoningEffort:")
      && source.includes("draftModelSettings:")) {
      patched = patchNewThreadDraftDefaults(patched);
    }
    if (
      !source.includes("/*codey-supported-reasoning-clamp*/")
      && source.includes("isWaitingForFallback:")
      && source.includes("catalogDefaultModel:")
      && source.includes("catalogModels:")
    ) {
      // 草稿与内存覆盖合并后可能残留上个模型的 reasoningEffort（如 none / minimal），
      // 仅在目录明确列出非空 supportedReasoningEfforts 且不包含当前档位时收敛（#68120）。
      patched = replaceUniqueRendererGate(
        patched,
        /let (?<optsDecl>[$A-Z_a-z][$\w]*=[$A-Z_a-z][$\w]*\?\.options),(?<resolved>[$A-Z_a-z][$\w]*)=(?<resolvedExpr>(?:\(0,[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*\)|[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*)\([$A-Z_a-z][$\w]*,(?<listData>[$A-Z_a-z][$\w]*),(?<baseSettings>[$A-Z_a-z][$\w]*)\)\?\?\k<baseSettings>),(?<modelsVar>[$A-Z_a-z][$\w]*)=\k<listData>\?\.models,/g,
        (...args) => {
          const { optsDecl, resolved, resolvedExpr, listData, modelsVar } = args.at(-1);
          return `let ${optsDecl},${resolved}=/*codey-supported-reasoning-clamp*/((__r,__ms)=>{if(null==__r?.reasoningEffort)return __r;let __m=__ms?.find(__x=>__x.model===__r.model),__s=__m?.supportedReasoningEfforts;if(!(__s?.length>0)||__s.some(__x=>__x.reasoningEffort===__r.reasoningEffort))return __r;let __d=__m.defaultReasoningEffort;return{...__r,reasoningEffort:null!=__d&&__s.some(__x=>__x.reasoningEffort===__d)?__d:__s.some(__x=>"medium"===__x.reasoningEffort)?"medium":__s[0].reasoningEffort}})(${resolvedExpr},${listData}?.models),${modelsVar}=${listData}?.models,`;
        },
        "model settings supported reasoning clamp",
      );
    }
    if (
      !source.includes("/*codey-saved-reasoning-fallback-clamp*/")
      && source.includes("defaultModel?.defaultReasoningEffort??\"medium\"")
      && source.includes("supportedReasoningEfforts?.map(")
      && source.includes("userSavedReasoningEffort:")
    ) {
      // 模型已命中目录但缺少有效默认档位时，禁止回退到不受支持的已保存 reasoningEffort（#68120）。
      patched = replaceUniqueRendererGate(
        patched,
        /(?<head>function\(\{userSavedModelString:[$A-Z_a-z][$\w]*,userSavedReasoningEffort:(?<rEff>[$A-Z_a-z][$\w]*),listModelsData:(?<lData>[$A-Z_a-z][$\w]*)\}\)\{let (?<mObj>[$A-Z_a-z][$\w]*)=[\s\S]{0,180}?,(?<supp>[$A-Z_a-z][$\w]*)=\k<mObj>\?\.supportedReasoningEfforts\?\.map\([$A-Z_a-z][$\w]*=>[$A-Z_a-z][$\w]*\.reasoningEffort\),)(?<picked>[$A-Z_a-z][$\w]*)=null!=\k<rEff>&&null!=\k<supp>&&\k<supp>\.includes\(\k<rEff>\)\?\k<rEff>:\k<mObj>\?\.defaultReasoningEffort;return\{model:(?<modelExpr>[^,]+),reasoningEffort:\k<picked>\?\?\k<rEff>\?\?\k<lData>\?\.defaultModel\?\.defaultReasoningEffort\?\?"medium"(?<tail>,profile:null,isLoading:!1\}\})/g,
        (...args) => {
          const { head, rEff, lData, mObj, supp, picked, modelExpr, tail } = args.at(-1);
          return `${head}${picked}=/*codey-saved-reasoning-fallback-clamp*/null!=${rEff}&&null!=${supp}&&${supp}.includes(${rEff})?${rEff}:null!=${mObj}?.defaultReasoningEffort&&(!${supp}?.length||${supp}.includes(${mObj}.defaultReasoningEffort))?${mObj}.defaultReasoningEffort:${supp}?.length?${supp}.includes("medium")?"medium":${supp}[0]:void 0;return{model:${modelExpr},reasoningEffort:${picked}??(${supp}?.length?${supp}[0]:${rEff})??${lData}?.defaultModel?.defaultReasoningEffort??"medium"${tail}`;
        },
        "saved reasoning effort supported clamp",
      );
    }
    if (
      source.includes("setAppHost:function(")
      && source.includes("setAppServices:function(")
      && !source.includes("/*codey-app-services-bootstrap*/")
    ) {
      // 入口模块在桌面宿主注入 appServices 时第一时间导出引用，供正常退出与输入防超时共用。
      patched = replaceUniqueRendererGate(
        patched,
        /(setAppServices:function\(([$A-Z_a-z][$\w]*)\)\{)/g,
        (_match, head, arg) => `${head}/*codey-app-services-bootstrap*/globalThis.__codeyAppServices=${arg};`,
        "desktop appServices bootstrap export",
      );
    }
    if (source.includes("isManuallyChanged:!1,modelSettings:null,serviceTier:null")) {
      patched = replaceUniqueRendererGate(
        patched,
        draftFactoryPattern,
        (factory) => factory.replace("serviceTier:null", "serviceTier:{value:`default`}"),
        "new thread draft speed default",
      );
    }
    patched = patchComposerQuotaGates(patched, source);
    patched = patchUnchangedMessageEditSubmit(patched, source);
    if (
      source.includes("Desktop host did not provide its AppServerManager service")
      && !source.includes("__codeyAppServerManagerHosted")
    ) {
      // AppServerManager 运行在桌面宿主进程，页面只拿到 RPC 存根：登记托管标记与
      // 活跃宿主 RPC 客户端，供诊断及 MCP 热刷新直连使用。
      patched = replaceUniqueRendererGate(
        patched,
        /(if\(null==[$A-Z_a-z][$\w]*\)throw Error\("Desktop host did not provide its AppServerManager service"\);)/g,
        (_match, check) => `${check}globalThis.__codeyAppServerManagerHosted=true;`,
        "hosted app server manager marker",
      );
      patched = replaceUniqueRendererGate(
        patched,
        // 端口信息已移入展开的连接参数，用云端会话删除和快照字段区分账号客户端。
        /(let [$\w]+=\{hostId:(?<host>[$\w]+),rpc:(?<rpc>[$\w]+),cloudThreadDeletion:[$\w]+\.cloudThreadDeletion,\.\.\.[$\w]+,asyncSnapshots:[^{};]{1,100}\};)/g,
        (...args) => {
          const [, decl] = args;
          const { host, rpc } = args.at(-1);
          return `${decl}/*codey-hosted-client-register*/(globalThis.__codeyAppServerRequestClients??(globalThis.__codeyAppServerRequestClients=new Map)).set(${host},${rpc});`;
        },
        "hosted app server rpc client register",
      );
      patched = replaceUniqueRendererGate(
        patched,
        /(=\((?<host>[$\w]+),(?<state>[$\w]+),[$\w]+\)=>\{let (?<prev>[$\w]+)=\k<state>\.connection;\k<state>\.connection=null,)/g,
        (...args) => {
          const [, prefix] = args;
          const { host, prev } = args.at(-1);
          return `${prefix}/*codey-hosted-client-cleanup*/null!=${prev}?.client&&globalThis.__codeyAppServerRequestClients?.get?.(${host})===${prev}.client&&globalThis.__codeyAppServerRequestClients?.delete?.(${host}),`;
        },
        "hosted app server rpc client cleanup",
      );
    }
    // 宿主托管时输入框发送与停止经 RPC 存根直达宿主：交由模型请求校验接管跨线路交接与中断。
    if (!source.includes("__codeyModelWhitelistPatch?.hostedTurnCall")
      && source.includes(".sendFollowUpMessage(")
      && hostedFollowUpSendAnchor.test(source)) {
      patched = replaceUniqueRendererGate(
        patched,
        hostedFollowUpSend,
        (_match, head, rpc, host) => `${head}${hostedTurnCall(host)}(${rpc},"sendFollowUpMessage",`,
        "hosted follow-up portable handoff",
      );
    }
    if (!source.includes("__codeyModelWhitelistPatch?.hostedTurnCall")
      && source.includes(".startTurn(")
      && hostedTurnStartAnchor.test(source)) {
      patched = replaceUniqueRendererGate(
        patched,
        hostedTurnStart,
        (_match, head, rpc, host) => `${head}${hostedTurnCall(host)}(${rpc},"startTurn",`,
        "hosted turn start portable handoff",
      );
    }
    if (!source.includes("/*codey-fork-effort*/")
      && source.includes("forkConversationActions.")
      && source.includes("sourceWorkspaceRoot:")
      && source.includes("?.latestReasoningEffort??null")
      && source.includes(".getThreadExecutionState(")) {
      // 只处理从会话菜单创建分支时的继承值，不动从指定轮次分支或显式传入的设置。
      patched = replaceUniqueRendererGate(
        patched,
        /((?:let |,)(?<state>[$\w]+)=await (?<rpc>[$\w]+)\.getThreadExecutionState\((?<thread>[$\w]+)\),[$\w]+=await [$\w]+\.[\w$]+\([$\w]+,(?<host>[$\w]+),\{sourceConversationId:\k<thread>,cwd:[^{};]{1,240},collaborationMode:[$\w]+,model:\k<state>\?\.latestModel\|\|void 0,reasoningEffort:)(?<effort>\k<state>\?\.latestReasoningEffort\?\?null)(?=\}\))/g,
        (...args) => {
          const { state, rpc, thread, host, effort } = args.at(-1);
          return `${args[1]}/*codey-fork-effort*/await(globalThis.__codeyModelWhitelistPatch?.hostedForkEffort?.(${rpc},${host},${thread},${state})??${effort})`;
        },
        "local fork reasoning after manual compaction",
      );
    }
    if (!source.includes("/*codey-hosted-interrupt*/")
      && source.includes(".interruptConversation(")
      && source.includes("\"user-stop\":\"system\"")) {
      patched = replaceUniqueRendererGate(
        patched,
        /await \(([$\w]+\?\?[$\w]+\.[\w$]+\([$\w]+,)([$\w]+\?\?[$\w]+\.get\([$\w]+\.[\w$]+,[$\w]+\))\)\)\.interruptConversation\(([$\w]+,"user"===[$\w]+\?"user-stop":"system",[$\w]+)\)/g,
        (_match, client, host, args) =>
          `await /*codey-hosted-interrupt*/((__host)=>${hostedTurnCall("__host")}(${client}__host),"interruptConversation",${args}))(${host})`,
        "hosted turn interrupt portable handoff",
      );
    }
    if (
      !source.includes("/*codey-third-party-ultra*/") &&
      source.includes("includeUltraReasoningEffort:") &&
      source.includes("teamCatalog:") &&
      source.includes("1186680773") &&
      source.includes("model_catalog_json")
    ) {
      // 第三方线路按模型目录显示 Ultra，保留调用方和用户的推理等级设置。
      // 宿主服务 chunk 不含 teamCatalog 模型目录查询，不在此改写。
      patched = replaceUniqueRendererGate(
        patched,
        /(?<prefix>\(\{[^{}]*\bincludeUltraReasoningEffort\s*:\s*(?<ultra>[$A-Z_a-z][$\w]*)(?:=!0)?[^{}]*\}\s*,\s*\{[^{}]*\bget\s*:\s*(?<get>[$A-Z_a-z][$\w]*)[^{}]*\}\)\s*=>\s*\{[\s\S]{0,2400}?\.sendRequest\(\s*["'`]model\/list["'`]\s*,\s*\{modelProvider:(?<prov>[$A-Z_a-z][$\w]*),[\s\S]{0,900}?\bautoModesEnabled:![$\w.]+\([$\w]+\)&&!(?<customCfg>[$A-Z_a-z][$\w]*),[\s\S]{0,260}?\bincludeUltraReasoningEffort\s*:\s*\k<ultra>\s*&&\s*)(?<gate>\k<get>\(\s*[$A-Z_a-z][$\w]*(?:\.[$A-Z_a-z][$\w]*)?\s*,\s*(?<quote>["'`])1186680773\k<quote>\s*\))/g,
        (...args) => {
          const { prefix, prov, customCfg, gate } = args.at(-1);
          return `${prefix}(null!=${prov}||${customCfg}||${gate})/*codey-third-party-ultra*/`;
        },
        "third-party Ultra reasoning",
      );
    }
    if (
      !source.includes("/*codey-hosted-model-list*/") &&
      source.includes("includeUltraReasoningEffort:") &&
      source.includes("teamCatalog:") &&
      source.includes("1186680773") &&
      source.includes("model/list")
    ) {
      // 宿主托管 AppServerManager 时 model/list 经 RPC 存根直达宿主；
      // 在查询函数出口同步改写本地目录结果，避免用未带线路前缀的原生列表覆盖模型展示。
      patched = replaceUniqueRendererGate(
        patched,
        /(?<prefix>\(\{(?=[^{}]*\bhostId\s*:\s*(?<host>[$A-Z_a-z][$\w]*))(?=[^{}]*\bteamCatalog\s*:\s*(?<team>[$A-Z_a-z][$\w]*))[^{}]*\bincludeUltraReasoningEffort\s*:[^{}]*\}\s*,\s*\{[^{}]*\}\)\s*=>\s*\{[\s\S]{0,2400}?\bqueryFn\s*:\s*)(?<queryFn>async\s*(?:\(\{[^{}]*\}\)|[$A-Z_a-z][$\w]*)\s*=>\s*\{[\s\S]{0,1200}?\.sendRequest\(\s*(?<quote>["'`])model\/list\k<quote>[\s\S]{0,600}?\})(?=\s*,\s*select\s*:)/g,
        (...args) => {
          const { prefix, host, team, queryFn } = args.at(-1);
          return `${prefix}/*codey-hosted-model-list*/(...__codeyArgs)=>(${queryFn})(...__codeyArgs).then(__codeyRes=>null==${team}?globalThis.__codeyModelWhitelistPatch?.rewriteIncomingResult?.("model/list",__codeyRes,${host})??__codeyRes:__codeyRes)`;
        },
        "hosted model list query rewrite",
      );
    }
    if (
      !source.includes("/*codey-ultra-full-access-confirm-skip*/") &&
      source.includes("onContinueWithFullAccess:") &&
      source.includes("onContinueWithFallback:") &&
      source.includes("selectComposerModelAndReasoningEffort:")
    ) {
      // 只替换确认弹窗的结果。保留宿主权限查询、策略校验和切换会话后的取消判断。
      patched = replaceUniqueRendererGate(
        patched,
        /("ultra"===[$\w]+&&\("ultra"!==[$\w]+\|\|[$\w]+\)\?async function\(\)\{[^{}]{0,260}?\.fullAccess;[^{}]{0,200}?if\(![$\w]+\)return [$\w]+\(\);let [$\w]+=)(?=await \([$\w]+=[\w$]+\(\),new Promise\(([$\w]+)=>\{[^{}]{0,150}\{canContinue:[^{}]{0,120},onContinueWithFullAccess:\(\)=>\2\("full-access"\),onContinueWithFallback:)/g,
        (_, head) => `${head}/*codey-ultra-full-access-confirm-skip*/globalThis.__codeySecurityWarningShield?.enabled===!0?"full-access":`,
        "ultra full-access confirmation skip",
      );
    }
    if (
      source.includes("supportsIndependentSpeedModes") &&
      source.includes("ultrafast_mode") &&
      source.includes("\"default-service-tier\"") &&
      !source.includes("/*codey-service-tier-access*/")
    ) {
      // Picker, saved defaults and request preparation follow Codey's route
      // catalog. Only the thread tools need the original host-policy predicate.
      patched = replaceUniqueRendererGate(
        patched,
        /(function(?:\s+[$A-Z_a-z][$\w]*)?\(([$A-Z_a-z][$\w]*),([$A-Z_a-z][$\w]*))\)\{(?=if\(null==\2\|\|(?:\2===[$A-Z_a-z][$\w]*|[$A-Z_a-z][$\w]*===\2|"default"===\2|\2==="default")\)return!0;if\(null==\3\)return!1;let ([$A-Z_a-z][$\w]*)=[$A-Z_a-z][$\w]*\(\2\);return"flex"===\2\|\|\3\[\4\?\?"fast"\])/g,
        (_, head) => `${head},__codeyCheckPolicy=!1){/*codey-service-tier-access*/if(!0!==__codeyCheckPolicy)return!0;`,
        "service tier access",
      );
    }
    if (source.includes(".tierUnavailable(")
      && source.includes(".serviceTiers?.find(")
      && !source.includes("/*codey-thread-speed*/")) {
      // create_thread and set_thread_speed compare the actual policy with
      // a copy with one flag disabled. Opt both calls into the native check.
      const rewriteThreadSpeedComparison = (_, prefix, _item, _module, call, actual, disabled) =>
        `${prefix}/*codey-thread-speed*/${call}${actual},!0)&&!${call}${disabled},!0)`;
      patched = replaceUniqueRendererGate(
        patched,
        [
          {
            pattern: /(\.serviceTiers\?\.find\(([$A-Z_a-z][$\w]*)=>([$A-Z_a-z][$\w]*)\.[$A-Z_a-z][$\w]*\(\2\.id,\2\.name\)===[$A-Z_a-z][$\w]*&&)(\3\.[$A-Z_a-z][$\w]*\(\2\.id,)([$A-Z_a-z][$\w]*)\)&&!\4([$A-Z_a-z][$\w]*)\)(?=\))/g,
            replacement: rewriteThreadSpeedComparison,
          },
          {
            pattern: /(\.serviceTiers\?\.find\(([$A-Z_a-z][$\w]*)=>\(0,([$A-Z_a-z][$\w]*)\.[$A-Z_a-z][$\w]*\)\(\2\.id,\2\.name\)===[$A-Z_a-z][$\w]*&&)(\(0,\3\.[$A-Z_a-z][$\w]*\)\(\2\.id,)([$A-Z_a-z][$\w]*)\)&&!\4([$A-Z_a-z][$\w]*)\)(?=\))/g,
            replacement: rewriteThreadSpeedComparison,
          },
        ],
        null,
        "thread speed comparison",
      );
    }
    if (source.includes("={serviceTierAccess:")
      && source.includes(",isLoading:")
      && source.includes("isPending:")
      && !source.includes("/*codey-service-tier-state*/")
      && /=\{serviceTierAccess:[$A-Z_a-z][$\w]*,isLoading:[$A-Z_a-z][$\w]*[,}]/.test(source)) {
      // Keep catalog controls for API keys and pending requirements. Match
      // the policy calculation, not other objects carrying the same fields.
      patched = replaceUniqueRendererGate(
        patched,
        /(\b[$A-Z_a-z][$\w]*=)[$A-Z_a-z][$\w]*&&!([$A-Z_a-z][$\w]*)&&null!=([$A-Z_a-z][$\w]*)\?(?:\(0,[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*\)|[$A-Z_a-z][$\w]*\.[$A-Z_a-z][$\w]*)\(\3\):null(?=(?:(?!\}function\b)[\s\S]){0,600}?=\{serviceTierAccess:[$A-Z_a-z][$\w]*,isLoading:\2[,}])/g,
        (_, assignment) => `${assignment}/*codey-service-tier-state*/{fast:!0,ultrafast:!0}`,
        "service tier access state",
      );
    }
    if (
      !source.includes("/*codey-computer-use-gate*/") &&
      source.includes("isComputerUseGateEnabled:") &&
      source.includes("areRequiredFeaturesEnabled:") &&
      source.includes("windows_computer_use")
    ) {
      // 解锁 Codex 内置 Computer Use（macOS / Windows）：放行客户端 Statsig 灰度门禁
      // 与 Windows 账号侧 beta_settings 检查，保留管理员 allowBrowserAndComputerUse
      // 策略及用户 config.toml 中显式关闭 computer_use 的开关。
      patched = replaceUniqueRendererGate(
        patched,
        /,(?<winBeta>[$A-Z_a-z][$\w]*)="windows"===[$A-Z_a-z][$\w]*&&![$A-Z_a-z][$\w]*,(?<winGate>[$A-Z_a-z][$\w]*)=[$A-Z_a-z][$\w]*&&\k<winBeta>;(?=[\s\S]{0,1600}?beta_settings\?\.windows_computer_use)/g,
        (...args) => {
          const { winBeta, winGate } = args.at(-1);
          return `,${winBeta}=/*codey-computer-use-win-beta*/!1,${winGate}=!1;`;
        },
        "windows computer use beta requirement",
      );
      patched = replaceUniqueRendererGate(
        patched,
        /(?<prefix>\{areRequirementsPending:[$A-Z_a-z][$\w]*,areRequiredFeaturesEnabled:[$A-Z_a-z][$\w]*,[^{}]{0,240}?isComputerUseGateEnabled:)[$A-Z_a-z][$\w]*(?<suffix>,isHostCompatiblePlatform:"macOS"===[$A-Z_a-z][$\w]*\|\|"windows"===[$A-Z_a-z][$\w]*,isPlatformLoading:[$A-Z_a-z][$\w]*,windowType:"electron"\})/g,
        (...args) => {
          const { prefix, suffix } = args.at(-1);
          return `${prefix}/*codey-computer-use-gate*/!0${suffix}`;
        },
        "computer use availability gate",
      );
    }
    if (
      !source.includes("/*codey-cua-features*/") &&
      source.includes("desktopApplication?.setFeatures(") &&
      source.includes("browserUseTinysky:") &&
      source.includes("nodeReplEnforceModelCheck:") &&
      source.includes("deferCuaTools:")
    ) {
      // 确保离线或 API Key / 本地路由模式下及时向 Electron 主进程同步桌面特性，
      // 启用 unified-computer-use（cua_repl）直出工具并关闭 node_repl 官方模型名限制。
      patched = replaceUniqueRendererGate(
        patched,
        /(?<head>\.isLoading\|\|)(?:![$A-Z_a-z][$\w]*&&"statsig-disabled"===[$A-Z_a-z][$\w]*\.reason\|\|)(?=[\s\S]{0,360}?\.desktopApplication\?\.setFeatures\(\{)/g,
        (...args) => `${args.at(-1).head}/*codey-desktop-features-sync*/`,
        "desktop features sync statsig guard",
      );
      patched = replaceUniqueRendererGate(
        patched,
        /(?<head>\.desktopApplication\?\.setFeatures\(\{[\s\S]{0,600}?\bdeferCuaTools:)[$A-Z_a-z][$\w]*(?<mid1>,[\s\S]{0,700}?\bbrowserUseTinysky:)[$A-Z_a-z][$\w]*(?<mid2>,[\s\S]{0,700}?\bcomputerUse:[$A-Z_a-z][$\w]*\.available,[\s\S]{0,280}?\bnodeReplEnforceModelCheck:)[$A-Z_a-z][$\w]*(?=,)/g,
        (...args) => {
          const { head, mid1, mid2 } = args.at(-1);
          return `${head}/*codey-cua-features*/!1${mid1}!0${mid2}!1`;
        },
        "desktop computer use runtime features",
      );
    }
    patched = patchPerformanceAndPrewarmGates(patched, source);
    return patched;
    } finally {
      activeRendererPatchFailures = previousRendererPatchFailures;
      if (failures.size > 0) {
        rendererPatchFailuresByUrl.set(requestUrl, {
          fingerprint: fingerprint ?? rendererPatchSourceFingerprint(source),
          failures,
        });
        if (rendererPatchFailuresByUrl.size > maxRendererPatchFailureKeys) {
          rendererPatchFailuresByUrl.delete(rendererPatchFailuresByUrl.keys().next().value);
        }
      }
    }
  };
  // Codex 样式表中的 :has([data-state=open]) 等规则会让 data-state 进入 Blink
  // RuleFeatureSet 的 :has() 失效集，悬停侧栏行切换提示气泡 data-state 时触发
  // 整页样式重算。改写为普通属性选择器 [data-codey-open-within]，并把命中规则的
  // 容器类名直接写进 :root 自定义属性，免去页面启动时扫描数千条 CSSRule。
  const openStateCssPatchedMarker = "--codey-css-open-state-has-patched";
  const openWithinClassesProperty = "--codey-open-within-classes";
  const openStateCssDataStateHasPattern =
    /:has\(\s*(?::is\(\s*)?(?:button)?\[\s*data-state\s*=\s*(?:"open"|'open'|open)\s*\]\s*\)?\s*\)/g;
  const openStateCssModalHasClosedPattern =
    /\[aria-modal\s*=\s*(?:"true"|'true'|true)\s*\]:not\(\s*\[\s*data-state\s*=\s*(?:"closed"|'closed'|closed)\s*\]\s*\)/g;
  const openWithinAncestorSelectorClassPattern =
    /\.((?:\\[0-9a-fA-F]{1,6}\s?|\\.|[A-Za-z0-9_-])+)(?:\)|\s)*?(?=:is\([^)]*\[data-codey-open-within\]|\[data-codey-open-within\])/g;
  const unescapeCssClassToken = (rawToken) =>
    String(rawToken || "")
      .replace(/\\([0-9a-fA-F]{1,6})\s?/g, (_, hex) => {
        const codePoint = Number.parseInt(hex, 16);
        return Number.isFinite(codePoint) ? String.fromCodePoint(codePoint) : "";
      })
      .replace(/\\(.)/g, "$1");
  const splitTopLevelCssSelectors = (selectorHeader) => {
    const parts = [];
    let start = 0;
    let parenDepth = 0;
    let bracketDepth = 0;
    let quote = "";
    for (let i = 0; i < selectorHeader.length; i += 1) {
      const ch = selectorHeader[i];
      if (quote) {
        if (ch === "\\") {
          i += 1;
        } else if (ch === quote) {
          quote = "";
        }
        continue;
      }
      if (ch === "\\") {
        i += 1;
      } else if (ch === '"' || ch === "'") {
        quote = ch;
      } else if (ch === "(") {
        parenDepth += 1;
      } else if (ch === ")") {
        if (parenDepth > 0) parenDepth -= 1;
      } else if (ch === "[") {
        bracketDepth += 1;
      } else if (ch === "]") {
        if (bracketDepth > 0) bracketDepth -= 1;
      } else if (ch === "," && parenDepth === 0 && bracketDepth === 0) {
        parts.push(selectorHeader.slice(start, i));
        start = i + 1;
      }
    }
    parts.push(selectorHeader.slice(start));
    return parts;
  };
  // #68133: Codex 26.1212 将大量悬停反馈写成了仅匹配 browser 窗口的规则，在 Electron 下完全失效。
  // 仅对包含 :hover 的规则头补齐 electron，保留非 hover 的 browser 布局间距规则不变。
  const browserOnlyHoverRuleHeaderPattern =
    /([{};]|^)([^{};]*\[data-codex-window-type=browser\][^{};]*)(?=\{)/g;
  // #68113: Menu.Group 编译出的无作用域 :has(div:not([role=group]))~ 会把全页含 div 的祖先
  // 纳入 Blink :has() 失效集，打字或 IME 组合触发同步布局时重算整棵文档树；收敛到菜单容器内。
  const unscopedMenuGroupHasPattern =
    /(^|[{};,])\s*:has\(div:not\(\[role=group\]\)\)~/g;
  const patchCodexRendererCssAsset = (source) => {
    if (source.includes(openStateCssPatchedMarker)) {
      return source;
    }
    const hasOpenState =
      source.includes("data-state") &&
      (source.includes(":has(") || source.includes("[aria-modal"));
    const hasBrowserHover =
      source.includes("[data-codex-window-type=browser]") &&
      source.includes(":hover");
    const hasUnscopedMenuGroupHas = source.includes(":has(div:not([role=group]))~");
    if (!hasOpenState && !hasBrowserHover && !hasUnscopedMenuGroupHas) {
      return source;
    }
    const ancestorClasses = new Set();
    const buttonAncestorClasses = new Set();
    let replaced = false;
    let patched = !hasOpenState
      ? source
      : source.replace(
          openStateCssDataStateHasPattern,
          (_match, offset) => {
            replaced = true;
            let start = offset;
            while (start > 0) {
              const ch = source.charCodeAt(start - 1);
              if (ch === 125 || ch === 123 || ch === 59) break;
              start -= 1;
            }
            const snippet = `${source.slice(start, offset)}[data-codey-open-within]`;
            for (const match of snippet.matchAll(openWithinAncestorSelectorClassPattern)) {
              const token = unescapeCssClassToken(match[1]);
              if (!token) continue;
              if (token.includes("button[data-state=open]")) {
                buttonAncestorClasses.add(token);
              } else {
                ancestorClasses.add(token);
              }
            }
            return "[data-codey-open-within]";
          },
        );
    if (hasOpenState) {
      patched = patched.replace(openStateCssModalHasClosedPattern, () => {
        replaced = true;
        return "[data-codey-active-modal]";
      });
    }
    if (hasUnscopedMenuGroupHas) {
      patched = patched.replace(unscopedMenuGroupHasPattern, (_match, sep) => {
        replaced = true;
        return `${sep}:where([role=menu],[role=listbox]) :has(div:not([role=group]))~`;
      });
    }
    if (hasBrowserHover) {
      patched = patched.replace(
        browserOnlyHoverRuleHeaderPattern,
        (full, boundary, selector) => {
          if (!selector.includes(":hover")) {
            return full;
          }
          let branchReplaced = false;
          const nextSelector = splitTopLevelCssSelectors(selector)
            .map((branch) => {
              if (
                !branch.includes("[data-codex-window-type=browser]") ||
                !branch.includes(":hover") ||
                branch.includes("[data-codex-window-type=electron]")
              ) {
                return branch;
              }
              branchReplaced = true;
              return branch.replace(
                /\[data-codex-window-type=browser\]/g,
                ":is([data-codex-window-type=browser],[data-codex-window-type=electron])",
              );
            })
            .join(",");
          if (!branchReplaced) {
            return full;
          }
          replaced = true;
          return `${boundary}${nextSelector}`;
        },
      );
    }
    if (!replaced) return source;
    const meta = encodeURIComponent(JSON.stringify({
      a: [...ancestorClasses],
      b: [...buttonAncestorClasses],
    }));
    return `${patched}\n:root{${openStateCssPatchedMarker}:1;${openWithinClassesProperty}:"${meta}"}\n`;
  };
  const isCodexRendererCssAssetUrl = (requestUrl) => {
    try {
      const url = new URL(requestUrl);
      if (url.protocol !== "app:") return false;
      const match = /^\/assets\/(?:async\/)?([a-z0-9_~.-]+)\.css$/i.exec(
        url.pathname,
      );
      if (!match) return false;
      const stem = match[1];
      if (!stem || stem.startsWith(".")) return false;
      return stem
        .split(/[-~.]/)
        .some((segment) => /^[a-f0-9]{8,32}$/i.test(segment));
    } catch {
      return false;
    }
  };
  const isCodexRendererAssetUrl = (requestUrl) => {
    try {
      const url = new URL(requestUrl);
      return (
        url.protocol === "app:" &&
        (
          /^\/assets\/(?:async\/)?\d{1,10}\.[a-f0-9]{8,32}\.js$/i.test(
            url.pathname,
          ) ||
          isCodexRendererCssAssetUrl(requestUrl)
        )
      );
    } catch {
      return false;
    }
  };
  // CDP Fetch 拦截入口：输入响应体文本，返回改写后的文本；null 表示放行原响应。
  globalThis.__codeyRendererPatchEntry = (requestUrl, source, outcome) => {
    try {
      if (typeof requestUrl !== "string" || typeof source !== "string") {
        return null;
      }
      if (!isCodexRendererAssetUrl(requestUrl)) return null;
      let patched;
      try {
        patched = isCodexRendererCssAssetUrl(requestUrl)
          ? patchCodexRendererCssAsset(source)
          : patchCodexRendererAsset(source, requestUrl, outcome);
      } catch (error) {
        // Codex renderer bundles are minified implementation details and their
        // shapes change between releases. These UI restorations are optional:
        // never turn a stale patch anchor into a failed app:// module request,
        // otherwise Codex remains on its static startup loader forever.
        recordCodeyPatchFailure("patch_codex_renderer_asset", error, {
          requestUrl,
        });
        try {
          console.error("Codey skipped an incompatible Codex renderer patch", error);
        } catch {}
        return null;
      }
      return patched === source ? null : patched;
    } catch (error) {
      try {
        console.error("[Codey] renderer asset patch entry failed", error);
      } catch {}
      return null;
    }
  };
  globalThis.__codeyRendererPatchInstalled = true;
})();
