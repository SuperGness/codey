import { useCallback, useMemo, useRef, useState } from "react";

import type { Config } from "./App.types";
import { configsHaveSameDraftValues, reconcileConfigDraft, type RetryStatusCodesDraft } from "./configDraft";

function onlyLocalRouterToggleChanged(current: Config, persisted: Config) {
  if (current.localRouterEnabled === persisted.localRouterEnabled) return false;
  const currentKeys = Object.keys(current) as Array<keyof Config>;
  if (currentKeys.length === Object.keys(persisted).length
    && currentKeys.every((key) => (
      key === "localRouterEnabled" || key === "settingsRevision" || Object.is(current[key], persisted[key])
    ))) {
    return true;
  }
  return JSON.stringify({
    ...current,
    localRouterEnabled: persisted.localRouterEnabled,
    settingsRevision: 0,
  }) === JSON.stringify({ ...persisted, settingsRevision: 0 });
}

export function useDraftConfig() {
  const [config, setConfig] = useState<Config | null>(null);
  const [configDirty, setDirty] = useState(false);
  const [retryStatusCodesDraft, setRetryStatusCodesDraft] = useState<RetryStatusCodesDraft | null>(null);
  const dirty = configDirty || Boolean(retryStatusCodesDraft?.error);
  const persistedConfigRef = useRef<Config | null>(null);
  const draftConfigRef = useRef(config);
  draftConfigRef.current = config;
  const retryStatusCodesDraftRef = useRef<RetryStatusCodesDraft | null>(null);
  retryStatusCodesDraftRef.current = retryStatusCodesDraft;

  const setPersistedConfig = useCallback((next: Config) => {
    persistedConfigRef.current = next;
    draftConfigRef.current = next;
    retryStatusCodesDraftRef.current = null;
    setConfig(next);
    setRetryStatusCodesDraft(null);
    setDirty(false);
  }, []);

  const pendingNativeRouterToggle = useMemo(() => Boolean(
    config &&
      persistedConfigRef.current &&
      !config.localRouterEnabled &&
      onlyLocalRouterToggleChanged(config, persistedConfigRef.current),
  ), [config]);

  const editConfig = useCallback((next: Config) => {
    let effective = next;
    if (!next.localRouterEnabled) {
      const saved = persistedConfigRef.current;
      if (retryStatusCodesDraftRef.current?.error && saved) {
        effective = { ...next, streamRetryStatusCodes: saved.streamRetryStatusCodes };
      }
      retryStatusCodesDraftRef.current = null;
      setRetryStatusCodesDraft(null);
    }
    draftConfigRef.current = effective;
    setConfig(effective);
    setDirty(!configsHaveSameDraftValues(effective, persistedConfigRef.current));
  }, []);

  const changeRetryStatusCodesDraft = useCallback((draft: RetryStatusCodesDraft | null) => {
    // 输入过程中保留上一个有效状态码，避免键入多位数中间态导致标签、计数和警告闪烁。
    retryStatusCodesDraftRef.current = draft;
    setRetryStatusCodesDraft(draft);
  }, []);

  function isOnlyNativeRouterToggle(current: Config) {
    const persisted = persistedConfigRef.current;
    return Boolean(persisted && onlyLocalRouterToggleChanged(current, persisted));
  }

  function adoptSavedConfig(incoming: Config, base: Config | null) {
    if (persistedConfigRef.current && incoming.settingsRevision < persistedConfigRef.current.settingsRevision) return null;
    const merged = reconcileConfigDraft(base, draftConfigRef.current, incoming);
    if (!merged) return null;
    const codesChanged = draftConfigRef.current?.streamRetryStatusCodes?.join() !== merged.config.streamRetryStatusCodes?.join();
    persistedConfigRef.current = incoming;
    draftConfigRef.current = merged.config;
    setConfig(merged.config);
    if (!merged.config.localRouterEnabled) {
      retryStatusCodesDraftRef.current = null;
      setRetryStatusCodesDraft(null);
    } else if (!merged.dirty && !retryStatusCodesDraftRef.current?.error) {
      retryStatusCodesDraftRef.current = null;
      setRetryStatusCodesDraft(null);
    } else if (codesChanged) {
      setRetryStatusCodesDraft(current => current?.error ? current : null);
    }
    return merged;
  }

  function adoptRouteConfig(incoming: Config) {
    return adoptSavedConfig(incoming, persistedConfigRef.current);
  }

  const updateDraft = useCallback((
    update: (current: Config) => Config,
  ) => {
    const current = draftConfigRef.current;
    if (!current) return;
    editConfig(update(current));
  }, [editConfig]);

  function discardDraft() {
    if (persistedConfigRef.current) setPersistedConfig(persistedConfigRef.current);
  }

  return {
    config,
    dirty,
    setDirty,
    retryStatusCodesDraft,
    changeRetryStatusCodesDraft,
    persistedConfigRef,
    setPersistedConfig,
    pendingNativeRouterToggle,
    canSyncCurrentProvider: !dirty || pendingNativeRouterToggle,
    editConfig,
    updateDraft,
    isOnlyNativeRouterToggle,
    adoptRouteConfig,
    adoptSavedConfig,
    discardDraft,
  };
}
