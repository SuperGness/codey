(() => {
  window.__codeyPetControlShieldCleanup?.();

  const enabled = ["__CODEY_SLIM_PET__"][0] === "true";
  const petControlIds = new Set([
    "settings.mini.show",
    "settings.mini.hide",
    "settings.nav.miniAndPets",
    "settings.overview.pets",
    "settings.personalization.mini.wake",
    "settings.personalization.mini.tuckAway",
    "settings.appshots.alwaysSendToMini.label",
    "settings.appshots.alwaysSendToMini.description",
    "settings.appshots.destination.automatic.description.mini",
    "codex.profileFooter.showMini",
    "codex.profileFooter.hideMini",
    "codex.profileFooter.showPet",
    "codex.profileFooter.hidePet",
    "codex.command.showMiniOverlay",
    "codex.command.hideMiniOverlay",
    "codex.command.wakeMiniOverlay",
    "codex.command.notchVoice",
    "codex.commandDescription.showMiniOverlay",
    "codex.commandDescription.tuckAwayMiniOverlay",
    "codex.commandDescription.notchVoice",
    "codex.commandMenu.miniPetSearchAlias",
    "codex.localConversation.remoteHostedPip.sendToPet",
    "notchVoice",
    "openAvatarOverlay",
    "petOverlay.hideMini",
    "petOverlay.closeMini",
  ]);
  const petControlIdPrefixes = [
    "settings.mini.",
    "settings.nav.mini",
    "settings.nav.pets.",
    "settings.personalization.mini.",
    "settings.personalization.avatars.",
    "settings.appshots.alwaysSendToMini.",
    "settings.chatGpt.personalization.pet.",
    "settings.pets.",
    "composer.petOverlaySlashCommand.",
    "petOverlay.",
    "pets.install.",
    "chatgpt.shared_pet.",
    "chatgpt.tpp.work_preview.card_upsell.create_pet.",
  ];
  // Guard against matching file names such as `pets.ts` or `petOverlay.tsx`
  // that can appear inside React props on code/file controls.
  const fileExtensionPattern = /\.(?:[cm]?[jt]sx?|json|ya?ml|toml|md|txt|css|scss|less|html?|svg|png|jpe?g|webp|gif|ico|pdf|csv|xml|sql|py|rs|rb|php|java|kt|swift|cpp|hpp|sh|zsh|bash|lock|zip|tar|gz|asar)$/i;
  // Matches dotted Codex intl keys for pet/mini overlay controls at strict dot
  // or camelCase boundaries so model IDs (e.g. "gpt-5.4-mini", "o4-mini") and
  // unrelated settings or shared avatar controls never match.
  const semanticPetControlIdPattern = /^(?:(?:[a-z][a-zA-Z0-9_-]*\.)*(?:petOverlay(?:[A-Z][a-zA-Z0-9_-]*)?|miniOverlay(?:[A-Z][a-zA-Z0-9_-]*)?|sendToPet(?:[A-Z][a-zA-Z0-9_-]*)?|alwaysSendToMini|miniAndPets|miniPet[A-Z][a-zA-Z0-9_-]*|(?:show|hide|wake|tuckAway|close|open|toggle)(?:Pet|Mini)(?:Overlay)?(?:[A-Z][a-zA-Z0-9_-]*)?|shared_pet|create_pet|choose_pet)(?:\.[a-zA-Z0-9_-]+)*|(?:settings|codex|composer|desktop|restricted|chatgpt)(?:\.[a-zA-Z0-9_-]+)*\.pets(?:\.[a-zA-Z0-9_-]+)*)$/;
  // Exact-match only: matching "mini" as a substring would also hide model
  // options such as "GPT-5.4-Mini" in the model picker.
  const petControlLabels = [
    "pet", "pets", "show pet", "hide pet", "send to pet", "create pet", "create your own pet",
    "宠物", "智能伙伴", "显示智能伙伴", "隐藏智能伙伴",
    "创建智能伙伴", "创建你的专属智能伙伴", "自定义智能伙伴",
    "发送给智能伙伴", "将画中画发送至智能伙伴", "唤醒或收起桌面智能伙伴",
    "寵物", "顯示寵物", "隱藏寵物", "建立寵物", "建立你的專屬寵物", "自訂寵物",
    "傳送至寵物", "將子母畫面傳送至寵物", "喚醒或收起桌面寵物",
    "智能拍檔", "顯示智能拍檔", "隱藏智能拍檔",
    "建立智能拍檔", "建立你的專屬智能拍檔", "自訂智能拍檔",
    "傳送至智能拍檔", "將畫中畫傳送至智能拍檔", "喚醒或收起桌面智能拍檔",
    "智慧精靈", "建立智慧精靈", "建立你的專屬智慧精靈", "自訂智慧精靈",
    "選擇工作模式的智慧精靈", "領養這隻智慧精靈",
    "mini", "minis", "mini & pets", "wake mini", "show mini", "tuck away mini", "hide mini", "close mini",
    "voice in mini", "在 mini 中使用语音", "mini 中的聲音", "迷你介面中的語音",
    "迷你", "唤醒 Mini", "收起 Mini", "关闭 Mini",
    "迷你界面", "显示迷你界面", "隐藏迷你界面", "迷你界面和智能伙伴",
    "喚醒 Mini", "顯示 Mini", "隱藏 Mini", "關閉 Mini",
    "迷你介面", "喚醒迷你介面", "顯示迷你介面", "收起迷你介面", "隱藏迷你介面", "關閉迷你介面",
    "迷你介面與寵物", "迷你介面與智能拍檔",
  ];
  const fallbackLabelPattern = new RegExp(
    `^(?:${petControlLabels.join("|")})$`,
    "i",
  );
  const controlSelector = "button, [role=button], [role=menuitem], [role=option], [role=tab]";
  const controlVerdictCache = typeof WeakMap === "function" ? new WeakMap() : null;

  const isPetControlId = (value) => (
    petControlIds.has(value)
    || (
      !fileExtensionPattern.test(value)
      && (
        petControlIdPrefixes.some((prefix) => value.startsWith(prefix))
        || (value.includes(".") && semanticPetControlIdPattern.test(value))
      )
    )
  );

  const reactPayloadSnapshot = (control) => {
    const internals = window.__codeySharedRuntime?.reactInternals?.(control);
    if (!Array.isArray(internals) || internals.length === 0) return [];
    return internals.map((internal) => internal?.memoizedProps ?? internal);
  };

  const optionPrimaryLabel = (control) => {
    if (control.getAttribute?.("role") !== "option") return "";
    const stack = [...(control.children || [])].reverse();
    while (stack.length) {
      const node = stack.pop();
      if (!node) continue;
      const children = node.children;
      if (children && children.length > 0) {
        for (let index = children.length - 1; index >= 0; index -= 1) {
          stack.push(children[index]);
        }
        continue;
      }
      const text = String(node.textContent || "").replace(/\s+/g, " ").trim();
      if (text) return text;
    }
    return "";
  };

  const isPetControl = (control) => {
    if (!(control instanceof HTMLElement)) return false;
    const descriptor = window.__codeyMutationDispatcher.controlDescriptor(control);
    if (
      fallbackLabelPattern.test(descriptor)
      || fallbackLabelPattern.test(optionPrimaryLabel(control))
    ) return true;

    const payloads = reactPayloadSnapshot(control);
    if (payloads.length === 0) return false;
    const cached = controlVerdictCache?.get(control);
    if (
      cached
      && cached.payloads.length === payloads.length
      && cached.payloads.every((payload, index) => payload === payloads[index])
    ) {
      return cached.verdict;
    }

    const verdict = window.__codeySharedRuntime.reactInternalGraphIncludes(
      control,
      isPetControlId,
    );
    controlVerdictCache?.set(control, { payloads, verdict });
    return verdict;
  };

  const createElementWalker = (root) => {
    let createTreeWalker = null;
    try {
      createTreeWalker = root?.ownerDocument?.createTreeWalker?.bind(root.ownerDocument)
        || (typeof document?.createTreeWalker === "function"
          ? document.createTreeWalker.bind(document)
          : null);
    } catch {
      return null;
    }
    if (!createTreeWalker) return null;
    try {
      const walker = createTreeWalker(root, 1 | 0x100 | 0x200 | 0x400);
      walker.currentNode = root;
      return walker;
    } catch {
      return null;
    }
  };

  // The fallback reads only the current node's child, sibling and parent links.
  // It never materialises the subtree, so a frame can stop between any two
  // nodes without paying a full DOM lookup first.
  const nextElement = (root, node) => {
    const children = node?.children;
    if (children?.[0]) return children[0];
    let current = node;
    while (current && current !== root) {
      const next = current.nextElementSibling;
      if (next) return next;
      current = current.parentElement;
    }
    return null;
  };

  const block = (root = document, options = {}) => {
    const maxNodes = Number.isInteger(options.maxNodes)
      ? Math.max(1, options.maxNodes)
      : Number.isInteger(options.maxControls)
        ? Math.max(1, options.maxControls)
        : Number.MAX_SAFE_INTEGER;
    if (!enabled) return 0;
    const traversalRoot = !(root instanceof HTMLElement)
      && root?.documentElement instanceof HTMLElement
      ? root.documentElement
      : root;
    const initialCursor = options.startCursor || null;
    if (initialCursor && !root?.contains?.(initialCursor)) {
      options.startCursor = null;
    }

    const walker = createElementWalker(traversalRoot);
    let node = options.startCursor || traversalRoot;
    let blocked = 0;
    let controlsInspected = 0;
    let nodesVisited = 0;
    let complete = false;
    let resumed = Boolean(options.startCursor);

    const visit = (current) => {
      nodesVisited += 1;
      if (!(current instanceof HTMLElement) || !current.matches?.(controlSelector)) {
        return;
      }
      controlsInspected += 1;
      if (!isPetControl(current)) return;
      const fullyBlocked = current.getAttribute("data-codey-pet-control-blocked") === "true"
        && current.getAttribute("aria-hidden") === "true"
        && current.getAttribute("tabindex") === "-1"
        && current.getAttribute("inert") !== null
        && String(current.style.display || "").startsWith("none")
        && (!("disabled" in current) || current.disabled);
      if (!fullyBlocked) {
        current.setAttribute("data-codey-pet-control-blocked", "true");
        current.setAttribute("aria-hidden", "true");
        current.setAttribute("tabindex", "-1");
        current.setAttribute("inert", "");
        current.style.setProperty("display", "none", "important");
        if ("disabled" in current && !current.disabled) current.disabled = true;
      }
      blocked += 1;
    };

    if (!resumed && node !== null) visit(node);
    while (nodesVisited < maxNodes) {
      if (resumed) {
        // A saved cursor means the previous frame already visited it. Seek
        // to it and advance once without charging the cursor to this frame.
        resumed = false;
        if (walker) {
          try {
            walker.currentNode = node;
            node = walker.nextNode();
          } catch {
            node = nextElement(traversalRoot, node);
          }
        } else {
          node = nextElement(traversalRoot, node);
        }
      } else if (walker) {
        try {
          node = walker.nextNode();
        } catch {
          options.startCursor = null;
          walker.currentNode = traversalRoot;
          block(root, options);
          return blocked;
        }
      } else {
        node = nextElement(traversalRoot, node);
      }
      if (!node) {
        complete = true;
        break;
      }
      visit(node);
    }

    options.onProgress?.({
      complete,
      controlsInspected,
      nextCursor: complete ? null : node,
      nodesVisited,
    });
    return blocked;
  };

  if (!enabled) {
    window.__codeyBlockNativePetControls = () => 0;
    window.__codeyPetControlShield = Object.freeze({
      enabled,
      block: () => 0,
      isPetControl,
    });
    window.__codeyPetControlShieldCleanup = () => {
      delete window.__codeyBlockNativePetControls;
      delete window.__codeyPetControlShield;
      delete window.__codeyPetControlShieldCleanup;
    };
    return;
  }

  const shieldLifecycle = window.__codeyMutationDispatcher?.createShieldLifecycle({
    attributeFilter: ["aria-label", "role", "title"],
    block,
    eventSelector: controlSelector,
    isControl: isPetControl,
    probeNodeLimit: 64,
  });
  window.__codeyBlockNativePetControls = block;
  window.__codeyPetControlShield = Object.freeze({ enabled, block, isPetControl });
  window.__codeyPetControlShieldCleanup = () => {
    shieldLifecycle?.cleanup();
    delete window.__codeyBlockNativePetControls;
    delete window.__codeyPetControlShield;
    delete window.__codeyPetControlShieldCleanup;
  };
  block();
})();
