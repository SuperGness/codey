import type { Config, ModelState, Profile, ProviderStatus } from "./App.types";
import { indexModelSettings, modelKey, modelSetting, uniqueModelIds } from "./modelIds";
import { enabledModelsForRoute, routeModelPrefix, routeProviderId } from "./modelRoutes";
import { fallbackRouteShortName, routeDisplayPrefix } from "./routeShortNames";
import {
  DEFAULT_THIRD_PARTY_REASONING_EFFORTS,
  MODEL_REASONING_EFFORT_LEVELS,
  resolveModelReasoningEfforts,
} from "./modelReasoningEfforts";

function metadataForModel<T>(metadata: ReadonlyMap<string, T>, modelId: string) {
  const exact = metadata.get(modelKey(modelId));
  if (exact) return exact;
  const separator = modelId.indexOf("/");
  return separator >= 0
    ? metadata.get(modelKey(modelId.slice(separator + 1)))
    : undefined;
}

export type SubagentModelOption = {
  value: string;
  label: string;
  modelId: string;
  routeId: string;
  providerId: string;
  routeName: string;
  routePrefix: string;
  official: boolean;
  supportedReasoningEfforts: string[];
  defaultReasoningEffort: string;
};

export function buildSubagentModelOptions(
  config: Config | null,
  modelState: ModelState,
  officialAccountAvailable: boolean,
  currentProvider: ProviderStatus["provider"] | null = null,
) {
  if (!config) return [];

  const officialMetadata = new Map(
    modelState.officialModels.map((model) => [modelKey(model.slug), model]),
  );
  const thirdPartyMetadata = new Map(
    (modelState.thirdPartyModelMetadata || []).map((model) => [
      modelKey(model.slug),
      model,
    ]),
  );
  const seenAliases = new Set<string>();
  const options: SubagentModelOption[] = [];

  const appendRoute = (
    profile: Profile | undefined,
    providerId: string,
    official: boolean,
    models: readonly string[],
  ) => {
    const routeId = profile?.id || providerId;
    const routeName = profile ? profile.name.trim() : currentProvider?.name.trim() || providerId;
    const routePrefix = profile ? routeDisplayPrefix(profile) : fallbackRouteShortName(routeName);
    const stored = indexModelSettings(
      official ? undefined : modelSetting(config.modelReasoningEffortsByProvider, providerId),
    );
    const capabilities = indexModelSettings(
      !official && config.localRouterEnabled && profile?.pluginOwnerId
        ? profile.pluginRouteSpec?.modelReasoningEfforts : undefined,
    );
    const prefix = config.localRouterEnabled && profile ? routeModelPrefix(profile) : "";
    for (const modelId of models) {
      const value = prefix ? prefix + modelId.trim() : modelId;
      const valueKey = modelKey(value);
      if (seenAliases.has(valueKey)) continue;
      seenAliases.add(valueKey);

      const metadata = metadataForModel(officialMetadata, modelId);
      const thirdParty = metadataForModel(thirdPartyMetadata, modelId);
      let efforts: string[];
      if (official && metadata) {
        efforts = metadata.supportedReasoningEfforts;
      } else {
        const levels = (thirdParty?.supportedReasoningEfforts ?? metadata?.supportedReasoningEfforts)
          ?.filter(level => MODEL_REASONING_EFFORT_LEVELS.includes(level));
        const template = levels?.length ? levels : DEFAULT_THIRD_PARTY_REASONING_EFFORTS;
        const key = modelKey(modelId);
        efforts = official ? template : resolveModelReasoningEfforts(
          template, stored.get(key), capabilities.get(key),
        ).efforts.map(effort => effort.value);
      }
      const supportedReasoningEfforts = efforts.length ? efforts : ["low"];
      const preferred = official && metadata
        ? metadata.defaultReasoningEffort || supportedReasoningEfforts[0]
        : thirdParty?.defaultReasoningEffort || "low";
      options.push({
        value, modelId, routeId, providerId, routeName, routePrefix, official,
        label: official && metadata ? metadata.displayName : modelId,
        supportedReasoningEfforts,
        defaultReasoningEffort: supportedReasoningEfforts.includes(preferred)
          ? preferred : supportedReasoningEfforts[0],
      });
    }
  };

  if (!config.localRouterEnabled) {
    const matchingProfile = currentProvider
      ? config.profiles.find((profile) =>
        profile.id === currentProvider.id ||
        routeProviderId(profile) === currentProvider.id)
      : config.profiles.find((profile) => profile.id === config.activeProfileId);
    if (matchingProfile?.enabled === false) return [];
    const providerId = currentProvider?.id ||
      (matchingProfile ? routeProviderId(matchingProfile) : "");
    if (!providerId) return [];
    const official = currentProvider?.official ??
      matchingProfile?.authMode === "officialAccount";
    const officialModels = modelState.officialModels
      .filter((model) => model.supported)
      .map((model) => model.slug);
    const models = official
      ? uniqueModelIds(
        officialModels.length > 0 ? officialModels : modelState.officialModelIds,
      )
      : modelState.thirdPartyModels;
    appendRoute(matchingProfile, providerId, official, models);
    return options;
  }

  const officialCatalog = [...modelState.officialModelIds, ...modelState.officialModels.map(model => model.slug)];
  for (const profile of config.profiles) {
    if (profile.enabled === false) continue;
    const official = profile.authMode === "officialAccount";
    // 存储账号的官方线路自带凭据，默认登录缺失时仍能由本地路由提供模型。
    if (official && !officialAccountAvailable && !profile.officialAccountId) continue;

    appendRoute(profile, routeProviderId(profile), official, enabledModelsForRoute(config, profile, officialCatalog));
  }

  return options;
}

export function resolveSubagentModelOption(
  options: readonly SubagentModelOption[],
  requestedValue: string,
  preferredProviderId?: string,
) {
  const requested = requestedValue.trim();
  if (!requested) return undefined;
  const requestedKey = modelKey(requested);

  let preferredRouteMatch: SubagentModelOption | undefined;
  let legacyMatch: SubagentModelOption | undefined;
  let legacyMatchIsUnique = true;
  for (const option of options) {
    if (modelKey(option.value) === requestedKey) return option;
    if (modelKey(option.modelId) !== requestedKey) continue;
    if (!preferredRouteMatch && option.providerId === preferredProviderId) {
      preferredRouteMatch = option;
    }
    if (legacyMatch) {
      legacyMatchIsUnique = false;
    } else {
      legacyMatch = option;
    }
  }
  return preferredRouteMatch || (legacyMatchIsUnique ? legacyMatch : undefined);
}
