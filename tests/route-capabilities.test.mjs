import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import ts from "typescript";

async function moduleUrl(name) {
  const source = await readFile(new URL(`../src/${name}.ts`, import.meta.url), "utf8");
  let code = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2020 } }).outputText;
  for (const dependency of [...code.matchAll(/from "\.\/(\w+)"/g)]) {
    code = code.replace(dependency[0], `from "${await moduleUrl(dependency[1])}"`);
  }
  return `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`;
}

test("disabled routes do not contribute subagent options while legacy routes stay enabled", async () => {
  const { buildSubagentModelOptions } = await import(await moduleUrl("subagentModels"));
  const config = { localRouterEnabled: true, profiles: [{ id: "enabled", name: "Enabled", authMode: "apiKey" }, { id: "disabled", name: "Disabled", authMode: "apiKey", enabled: false }], selectedModelsByProvider: { enabled: ["model"], disabled: ["model"] }, declaredOfficialModelsByProvider: {} };
  const options = buildSubagentModelOptions(config, { officialModels: [], officialModelIds: [] }, true);
  assert.deepEqual(options.map((option) => option.value), ["enabled/model"]);
});

test("failed official sync keeps only the requested account's saved catalog and selection", async () => {
  const { savedOfficialModelState, enabledModelsForRoute } = await import(await moduleUrl("modelRoutes"));
  const config = {
    upstreamModelsByProvider: { first: ["other"], second: ["shared", "gpt-6.3-astra"] },
    selectedModelsByProvider: { first: ["other"], second: ["GPT-6.3-Astra"] },
  };
  const active = {
    officialModelIds: ["other", "shared"],
    officialModels: [{ slug: "other", supported: true }, { slug: "shared", supported: true }],
    thirdPartyModels: ["unrelated"],
  };
  const cached = savedOfficialModelState(config, "second", active);
  assert.deepEqual(cached.officialModelIds, ["shared", "gpt-6.3-astra"]);
  assert.deepEqual(cached.officialModels.filter(model => model.supported).map(model => model.slug), ["gpt-6.3-astra"]);
  assert.deepEqual(cached.thirdPartyModels, []);
  assert.deepEqual(savedOfficialModelState(config, "never-synced", active).officialModelIds, []);
  delete config.selectedModelsByProvider.second;
  assert.deepEqual(enabledModelsForRoute(config, { id: "second", authMode: "officialAccount" }, active.officialModelIds), cached.officialModelIds);
});

test("route ordering puts enabled routes first and preserves each group's saved order", async () => {
  const { sortRoutesByEnabled } = await import(await moduleUrl("modelRoutes"));
  const profiles = [
    { id: "disabled-a", enabled: false },
    { id: "legacy" },
    { id: "enabled", enabled: true },
    { id: "disabled-b", enabled: false },
  ];
  const ids = (routes) => sortRoutesByEnabled(routes).map(({ id }) => id);
  assert.deepEqual(ids(profiles), ["legacy", "enabled", "disabled-a", "disabled-b"]);
  assert.deepEqual(ids(profiles.map((route) => route.id === "enabled" ? { ...route, enabled: false } : route)), ["legacy", "disabled-a", "enabled", "disabled-b"]);
  assert.deepEqual(ids(profiles.map((route) => route.id === "disabled-b" ? { ...route, enabled: true } : route)), ["legacy", "enabled", "disabled-b", "disabled-a"]);
  assert.deepEqual(profiles.map(({ id }) => id), ["disabled-a", "legacy", "enabled", "disabled-b"]);
  assert.deepEqual(ids([]), []);
});

test("preview configuration persists and prunes model context declarations", async () => {
  const source = await readFile(new URL("../src/dev/mockApi.ts", import.meta.url), "utf8");
  assert.match(source, /modelReasoningEffortsByProvider: \{\}/);
  assert.match(source, /id: "primary",\s+enabled: true/);
  assert.match(source, /args\.reasoningEfforts/);
  assert.match(source, /availableModels/);
  assert.doesNotMatch(source, /supports1MContext|available1MModels/);
  assert.match(source, /线路已禁用，不能同步模型/);
});
