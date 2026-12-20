import assert from "node:assert/strict";
import test from "node:test";
import { autoStubModule, collectElements, createModuleGraph, elementProps } from "./helpers/jsx-tree.mjs";
import { loadTypeScriptModule } from "./helpers/load-typescript-module.mjs";

const capability = ["low", "medium", "high", "xhigh"];
const template = [...capability, "max", "ultra"];
const allLevels = [...template, "persistent"];
const efforts = (levels) => levels.map((level) => ({ level, value: level }));
const model = "gpt-6-astra";

test("插件能力独立于上游模板与用户勾选，旧高档位收敛且去重", async () => {
  const { resolveModelReasoningEfforts } = await loadTypeScriptModule(
    new URL("../src/modelReasoningEfforts.ts", import.meta.url),
  );
  const narrowed = resolveModelReasoningEfforts(template, efforts(["high"]), capability);
  assert.deepEqual(narrowed.autoEfforts, efforts(capability));
  assert.deepEqual(narrowed.efforts, efforts(["high"]));
  const migrated = resolveModelReasoningEfforts(allLevels, [
    { level: "xhigh", value: "ultra" },
    ...efforts(["max", "ultra", "persistent"]),
  ], capability);
  assert.deepEqual(migrated.efforts, efforts(["xhigh"]));
  assert.deepEqual(resolveModelReasoningEfforts(allLevels, efforts(allLevels), undefined).efforts, efforts(allLevels));
  assert.deepEqual(resolveModelReasoningEfforts(allLevels, efforts(allLevels), allLevels).efforts, efforts(allLevels));
});

function picker({ plugin = true, declared = true, stored = efforts(["high"]) } = {}) {
  const config = {
    activeProfileId: "route-id",
    localRouterEnabled: true,
    profiles: [{
      id: "route-id", sourceProviderId: "different-provider-id", authMode: "apiKey",
      ...(plugin ? { pluginOwnerId: "dev.codey.excel-bridge" } : {}),
      ...(declared ? { pluginRouteSpec: { modelReasoningEfforts: { [model.toUpperCase()]: capability } } } : {}),
    }],
    selectedModelsByProvider: { "different-provider-id": [model] },
    modelReasoningEffortsByProvider: { "different-provider-id": { [model]: stored } },
  };
  const state = {
    officialModels: [], officialModelIds: [], thirdPartyModels: [model],
    manualThirdPartyModels: [], upstreamModels: [model], defaultModel: model,
    thirdPartyModelMetadata: [{ slug: model, autoSupportedReasoningEfforts: template }],
  };
  const graph = createModuleGraph(new URL("../src/useModelSelection.ts", import.meta.url), {
    stubs: { "./subagentModels": { buildSubagentModelOptions: () => [] } },
  });
  const render = () => {
    graph.restart();
    return graph.exports.useModelSelection({
      config, currentProvider: { id: "different-provider-id", official: false },
      officialAccountAvailable: false,
    });
  };
  render().openModelPicker(state);
  return render;
}

test("模型编辑器按所属线路提供四档，恢复自动适配不会保留用户缩小范围", () => {
  const render = picker();
  assert.deepEqual(render().modelPickerReasoningCapabilities, { [model]: capability });
  assert.deepEqual(render().reasoningEffortAutoByModel[model], efforts(capability));
  assert.deepEqual(render().draftReasoningEfforts[model], efforts(["high"]));
  render().resetDraftReasoningEffort(model);
  assert.deepEqual(render().draftReasoningEfforts[model], efforts(capability));
  const legacy = picker({ stored: efforts(["max", "ultra"]) });
  assert.deepEqual(legacy().draftReasoningEfforts[model], efforts(["xhigh"]));
});

test("普通线路和未声明能力的插件继续使用原有模板", () => {
  for (const options of [{ plugin: false }, { declared: false }]) {
    const render = picker({ ...options, stored: efforts(template) });
    assert.deepEqual(render().modelPickerReasoningCapabilities, {});
    assert.deepEqual(render().reasoningEffortAutoByModel[model], efforts(template));
    assert.deepEqual(render().draftReasoningEfforts[model], efforts(template));
  }
});

test("思考强度菜单仅展示明确允许的档位", () => {
  const graph = createModuleGraph(new URL("../src/components/ModelSettingsFields.tsx", import.meta.url), {
    stubs: {
      "@heroui/react": autoStubModule("heroui"),
      "@tabler/icons-react": autoStubModule("icons"),
      "./ui": autoStubModule("ui"),
    },
  });
  for (const supportedLevels of [capability, undefined]) {
    const tree = graph.exports.ModelSettingsFields({
      model, disabled: false, onChange() {},
      reasoning: { supportedLevels, autoEfforts: efforts(capability), efforts: efforts(["high"]), onChange() {}, onReset() {} },
    });
    const levels = collectElements(tree, (node) =>
      elementProps(node)?.["aria-label"]?.startsWith(`${model} 支持思考强度 `),
    ).map((node) => elementProps(node)["aria-label"].split(" ").at(-1));
    assert.deepEqual(levels, supportedLevels ?? allLevels);
  }
});

test("子代理同名模型按各自线路限制档位，普通线路保留六档", () => {
  const graph = createModuleGraph(new URL("../src/subagentModels.ts", import.meta.url));
  const config = {
    localRouterEnabled: true,
    profiles: [
      { id: "ppt", name: "PPT", authMode: "apiKey", pluginOwnerId: "plugin", pluginRouteSpec: { modelReasoningEfforts: { [model]: capability } } },
      { id: "plain", name: "Plain", authMode: "apiKey" },
    ],
    selectedModelsByProvider: { ppt: [model], plain: [model] },
    declaredOfficialModelsByProvider: {},
  };
  const state = { officialModels: [], officialModelIds: [], thirdPartyModelMetadata: [{ slug: model, supportedReasoningEfforts: template, defaultReasoningEffort: "ultra" }] };
  const options = graph.exports.buildSubagentModelOptions(config, state, false);
  assert.deepEqual(options.find((item) => item.routeId === "ppt").supportedReasoningEfforts, capability);
  assert.deepEqual(options.find((item) => item.routeId === "plain").supportedReasoningEfforts, template);
  config.modelReasoningEffortsByProvider = { ppt: { [model]: efforts(["high"]) } };
  const narrowed = graph.exports.buildSubagentModelOptions(config, state, false);
  assert.deepEqual(narrowed.find((item) => item.routeId === "ppt").supportedReasoningEfforts, ["high"]);
});

test("普通子代理线路按所属 provider 读取声明，修改声明与切换线路后重新计算", () => {
  const graph = createModuleGraph(new URL("../src/subagentModels.ts", import.meta.url));
  const modelId = "devin/swe-2";
  const config = {
    activeProfileId: "current-route",
    localRouterEnabled: true,
    profiles: [
      { id: "current-route", sourceProviderId: "current-provider", name: "Current", authMode: "apiKey" },
      { id: "other-route", sourceProviderId: "other-provider", name: "Other", authMode: "apiKey" },
    ],
    selectedModelsByProvider: { "current-provider": [modelId], "other-provider": [modelId] },
    declaredOfficialModelsByProvider: {},
    modelReasoningEffortsByProvider: {
      "other-provider": { [modelId.toUpperCase()]: efforts([...capability, "max"]) },
      "other-route": { [modelId]: efforts(["ultra"]) },
    },
  };
  const state = {
    officialModels: [], officialModelIds: [], thirdPartyModels: [modelId],
    thirdPartyModelMetadata: [{ slug: modelId, supportedReasoningEfforts: capability, defaultReasoningEffort: "high" }],
  };
  const build = (providerId = "current-provider") => graph.exports.buildSubagentModelOptions(
    config, state, false, { id: providerId, official: false },
  );
  const options = build();
  assert.deepEqual(options.find((item) => item.routeId === "current-route").supportedReasoningEfforts, capability);
  assert.deepEqual(options.find((item) => item.routeId === "other-route").supportedReasoningEfforts, [...capability, "max"]);
  config.modelReasoningEffortsByProvider["other-provider"][modelId.toUpperCase()] = efforts(["max"]);
  const changed = build("other-provider").find((item) => item.routeId === "other-route");
  assert.deepEqual(changed.supportedReasoningEfforts, ["max"]);
  assert.equal(changed.defaultReasoningEffort, "max");
  config.localRouterEnabled = false;
  assert.deepEqual(build("other-provider")[0].supportedReasoningEfforts, ["max"]);
  assert.deepEqual(build()[0].supportedReasoningEfforts, capability);
  delete config.modelReasoningEffortsByProvider["other-provider"];
  assert.deepEqual(build("other-provider")[0].supportedReasoningEfforts, capability);
});

test("子代理保留声明的上游取值并遵守插件能力范围", () => {
  const graph = createModuleGraph(new URL("../src/subagentModels.ts", import.meta.url));
  const config = {
    localRouterEnabled: true,
    profiles: [
      { id: "plain", name: "Plain", authMode: "apiKey" },
      { id: "plugin", name: "Plugin", authMode: "apiKey", pluginOwnerId: "plugin", pluginRouteSpec: { modelReasoningEfforts: { [model]: capability } } },
    ],
    selectedModelsByProvider: { plain: [model], plugin: [model] },
    declaredOfficialModelsByProvider: {},
    modelReasoningEffortsByProvider: {
      plain: { [model]: [{ level: "xhigh", value: "max" }] },
      plugin: { [model]: [{ level: "xhigh", value: "max" }, ...efforts(["max", "ultra"])] },
    },
  };
  const state = { officialModels: [], officialModelIds: [], thirdPartyModelMetadata: [] };
  const options = graph.exports.buildSubagentModelOptions(config, state, false);
  assert.deepEqual(options.find((item) => item.routeId === "plain").supportedReasoningEfforts, ["max"]);
  assert.deepEqual(options.find((item) => item.routeId === "plugin").supportedReasoningEfforts, ["xhigh"]);
});

test("官方子代理同名模型保持官方能力，不采用第三方或用户声明", () => {
  const graph = createModuleGraph(new URL("../src/subagentModels.ts", import.meta.url));
  const config = {
    localRouterEnabled: true,
    profiles: [
      { id: "plain", name: "Plain", authMode: "apiKey" },
      { id: "official", name: "Official", authMode: "officialAccount" },
    ],
    selectedModelsByProvider: { plain: [model], official: [model] },
    declaredOfficialModelsByProvider: {},
    modelReasoningEffortsByProvider: {
      plain: { [model]: efforts(["max"]) },
      official: { [model]: efforts(["ultra"]) },
    },
  };
  const state = {
    officialModels: [{ slug: model, supportedReasoningEfforts: capability, defaultReasoningEffort: "high" }],
    officialModelIds: [model],
    thirdPartyModelMetadata: [{ slug: model, supportedReasoningEfforts: template }],
  };
  const options = graph.exports.buildSubagentModelOptions(config, state, true);
  assert.deepEqual(options.find((item) => item.routeId === "plain").supportedReasoningEfforts, ["max"]);
  const official = options.find((item) => item.routeId === "official");
  assert.deepEqual(official.supportedReasoningEfforts, capability);
  assert.equal(official.defaultReasoningEffort, "high");
});

test("上游模型名与对象属性同名时，编辑和保存仍按真实模型 ID 区分", async () => {
  const ids = ["constructor", "__proto__", "Vendor/MODEL"];
  const saved = [];
  const graph = createModuleGraph(new URL("../src/useModelSelection.ts", import.meta.url), {
    stubs: { "./api": { invoke: async (_, args) => { saved.push(args); return {}; } } },
  });
  const config = {
    localRouterEnabled: true, activeProfileId: "r", profiles: [{ id: "r", name: "R" }],
    selectedModelsByProvider: { r: ids }, declaredOfficialModelsByProvider: {},
    modelReasoningEffortsByProvider: { r: Object.fromEntries(ids.map(id => [id.toLowerCase(), efforts(["high"])])) },
  };
  const render = () => {
    graph.restart();
    return graph.exports.useModelSelection({
      config, currentProvider: null, runOperation: (_, run) => run(), applyConfigResult: () => false,
    });
  };
  render().openModelPicker({
    upstreamModels: ids, thirdPartyModels: ids, manualThirdPartyModels: [],
    officialModels: [], officialModelIds: [],
  }, "", "r");
  for (const id of ids) assert.deepEqual(render().draftReasoningEfforts[id.toLowerCase()], efforts(["high"]));
  render().updateDraftModelContext("__proto__", { contextWindowTokens: 120000 });
  await render().saveModelSelection();
  assert.deepEqual(Object.keys(saved[0].reasoningEfforts), ids);
  assert.deepEqual(saved[0].modelContexts, { ["__proto__"]: { contextWindowTokens: 120000 } });
});

test("非 ASCII 模型 ID 和同名对象属性不会让其他线路的配置失效", () => {
  const graph = createModuleGraph(new URL("../src/subagentModels.ts", import.meta.url));
  const config = {
    localRouterEnabled: true,
    profiles: [
      { id: "empty", sourceProviderId: "constructor", name: "Empty", authMode: "apiKey" },
      { id: "active", sourceProviderId: "__proto__", name: "Active", authMode: "apiKey" },
    ],
    selectedModelsByProvider: { ["__proto__"]: ["É/Model", "é/model", "É/MODEL"] },
    declaredOfficialModelsByProvider: {},
    modelReasoningEffortsByProvider: {
      ["__proto__"]: { "É/model": efforts(["high"]), "é/model": efforts(["low"]) },
    },
  };
  const state = { officialModels: [], officialModelIds: [], thirdPartyModelMetadata: [] };
  const options = graph.exports.buildSubagentModelOptions(config, state, false);
  assert.deepEqual(options.map(x => [x.routeId, x.modelId, x.supportedReasoningEfforts]), [
    ["active", "É/Model", ["high"]],
    ["active", "é/model", ["low"]],
  ]);
});
