import type { Config, Profile } from "./App.types";
import { modelKey, modelSetting, uniqueModelIds } from "./modelIds";

export function routeProviderId(profile: Profile) {
  return profile.sourceProviderId || profile.id;
}

export function enabledModelsForRoute(config: Config, profile: Profile, officialCatalog: readonly string[]) {
  const providerId = routeProviderId(profile);
  const selected = modelSetting(config.selectedModelsByProvider, providerId) ?? [];
  if (profile.authMode === "officialAccount") {
    return uniqueModelIds(selected.length ? selected : officialCatalog);
  }
  const declared = modelSetting(config.declaredOfficialModelsByProvider, providerId) ?? [];
  return uniqueModelIds([...selected, ...declared]);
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
