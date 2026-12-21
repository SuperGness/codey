import type { Config, ModelState, Profile } from "./App.types";
import { modelKey, modelSetting, uniqueModelIds } from "./modelIds";

export function routeProviderId(profile: Profile) {
  return profile.sourceProviderId || profile.id;
}

export function enabledModelsForRoute(config: Config, profile: Profile, officialCatalog: readonly string[]) {
  const providerId = routeProviderId(profile);
  const selected = modelSetting(config.selectedModelsByProvider, providerId) ?? [];
  if (profile.authMode === "officialAccount") {
    const available = modelSetting(config.upstreamModelsByProvider, providerId) ?? officialCatalog;
    return uniqueModelIds(selected.length ? selected : available);
  }
  const declared = modelSetting(config.declaredOfficialModelsByProvider, providerId) ?? [];
  return uniqueModelIds([...selected, ...declared]);
}

// 同步失败时只用目标线路上次保存的目录和勾选，其他线路只能提供同名模型的显示信息。
export function savedOfficialModelState(config: Config, providerId: string, catalog: ModelState): ModelState {
  const officialModelIds = modelSetting(config.upstreamModelsByProvider, providerId) ?? [];
  const selected = modelSetting(config.selectedModelsByProvider, providerId) ?? officialModelIds;
  const enabled = new Set(selected.map(modelKey));
  const metadata = new Map(catalog.officialModels.map(model => [modelKey(model.slug), model]));
  return {
    officialModelIds,
    officialModels: officialModelIds.map(slug => {
      const model = metadata.get(modelKey(slug));
      return {
        slug,
        displayName: model?.displayName ?? slug,
        supported: enabled.has(modelKey(slug)),
        supportedReasoningEfforts: model?.supportedReasoningEfforts ?? [],
        defaultReasoningEffort: model?.defaultReasoningEffort ?? "low",
      };
    }),
    thirdPartyModels: [],
    manualThirdPartyModels: [],
    upstreamModels: [],
    defaultModel: selected[0] ?? "",
  };
}

export function sortRoutesByEnabled(profiles: readonly Profile[]) {
  return [...profiles].sort(
    (left, right) => Number(left.enabled === false) - Number(right.enabled === false),
  );
}

const routeComponentEncoder = new TextEncoder();

function encodeRouteComponent(value: string) {
  const bytes = routeComponentEncoder.encode(value.trim());
  return Array.from(bytes, (byte) => {
    const char = String.fromCharCode(byte);
    return /[A-Za-z0-9._-]/.test(char)
      ? char
      : `%${byte.toString(16).toUpperCase().padStart(2, "0")}`;
  }).join("");
}

export function routeModelPrefix(profile: Profile) {
  return `${encodeRouteComponent(routeProviderId(profile))}/`;
}

export function routeModelAlias(profile: Profile, model: string) {
  return routeModelPrefix(profile) + model.trim();
}

export function globalDefaultForRoute(
  config: Config,
  profile: Profile,
  models: string[],
) {
  if (!models.length) return "";
  const prefix = modelKey(routeModelPrefix(profile));
  const selected = modelKey(config.defaultModel);
  if (!selected.startsWith(prefix)) return "";
  const id = selected.slice(prefix.length);
  return models.find((model) => modelKey(model) === id) || "";
}
