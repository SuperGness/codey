import assert from "node:assert/strict";
import test from "node:test";

import { loadTypeScriptModule } from "./helpers/load-typescript-module.mjs";
import { autoStubModule, collectElements, createModuleGraph, elementProps } from "./helpers/jsx-tree.mjs";

const shortNames = await loadTypeScriptModule(
  new URL("../src/routeShortNames.ts", import.meta.url),
);

test("third-party route short names are required and limited to four characters", () => {
  assert.equal(shortNames.MAX_ROUTE_SHORT_NAME_CHARACTERS, 4);
  assert.equal(shortNames.validateThirdPartyRouteShortName(""), "请输入短名称");
  assert.equal(shortNames.validateThirdPartyRouteShortName("   "), "请输入短名称");
  assert.equal(shortNames.validateThirdPartyRouteShortName("中转"), "");
  assert.equal(shortNames.validateThirdPartyRouteShortName("中转线路"), "");
  assert.equal(
    shortNames.validateThirdPartyRouteShortName("中转线路名"),
    "短名称最多 4 个字符",
  );
  assert.equal(
    shortNames.validateThirdPartyRouteShortName("官"),
    "短名称 官 仅供官方账号使用",
  );
  assert.equal(
    shortNames.validateThirdPartyRouteShortName(
      "中转",
      [{ id: "existing", authMode: "apiKey", officialAccount: false, shortName: "中转" }],
      "draft",
    ),
    "短名称 中转 已被其他线路使用",
  );
});

test("route labels use the first two name characters or a custom short name", () => {
  const officialDefault = {
    authMode: "officialAccount",
    officialAccount: true,
    name: "OpenAI 官方直登",
    shortName: "",
  };
  const officialCustom = {
    authMode: "officialAccount",
    officialAccount: true,
    name: "OpenAI 官方直登",
    shortName: "官1",
  };
  const relay = {
    authMode: "apiKey",
    officialAccount: false,
    name: "备用中转线路",
    shortName: "备",
  };

  assert.equal(shortNames.fallbackRouteShortName(" 备用中转 "), "备用");
  assert.equal(shortNames.fallbackRouteShortName("😀备用"), "😀备");
  assert.equal(shortNames.fallbackRouteShortName("主"), "主");
  assert.equal(shortNames.prefixedRouteName({ ...officialDefault, name: "Plus" }), "[Pl] Plus");
  assert.equal(shortNames.prefixedRouteName(officialCustom), "[官1] OpenAI 官方直登");
  assert.equal(shortNames.prefixedRouteName({ ...relay, shortName: "", name: "自建" }), "[自建] 自建");
  assert.equal(shortNames.prefixedRouteName({ ...relay, shortName: " 晚 ", name: "晚安" }), "[晚] 晚安");
  assert.equal(shortNames.prefixedRouteName({ ...relay, name: "" }), "备");
  assert.equal(shortNames.prefixedRouteName({ ...relay, name: "   " }), "备");
});

test("the native provider model options use the same fallback without a stored route", () => {
  const { exports } = createModuleGraph(new URL("../src/subagentModels.ts", import.meta.url));
  const modelState = {
    officialModels: [],
    officialModelIds: ["gpt-6-luna"],
    thirdPartyModels: ["gpt-6-luna"],
  };
  const config = { profiles: [], localRouterEnabled: false };
  for (const [name, official, expected] of [["Plus", true, "Pl"], ["😀备用", false, "😀备"]]) {
    const options = exports.buildSubagentModelOptions(config, modelState, true, {
      id: "native",
      name,
      official,
    });
    assert.equal(options[0].routePrefix, expected);
    assert.equal(options[0].value, "gpt-6-luna");
  }
});

test("official route short names are required and only conflict with third-party routes", () => {
  const profiles = [
    {
      id: "official",
      authMode: "officialAccount",
      officialAccount: true,
      name: "官方线路",
      shortName: "官",
    },
    {
      id: "relay",
      authMode: "apiKey",
      officialAccount: false,
      name: "中转线路",
      shortName: "中转",
    },
  ];

  assert.equal(shortNames.validateOfficialRouteShortName(""), "请输入短名称");
  assert.equal(shortNames.validateOfficialRouteShortName("   "), "请输入短名称");
  assert.equal(shortNames.validateOfficialRouteShortName("自"), "");
  assert.equal(shortNames.validateOfficialRouteShortName("官方线路"), "");
  assert.equal(
    shortNames.validateOfficialRouteShortName("官方线路名"),
    "短名称最多 4 个字符",
  );
  assert.equal(
    shortNames.validateOfficialRouteShortName("中转", profiles),
    "短名称「中转」已被其他线路使用",
  );
});

test("official settings allow an empty long name and reject an empty short name", () => {
  const { exports } = createModuleGraph(new URL("../src/officialRouteSettings.ts", import.meta.url));
  const draft = { routeName: "", routeShortName: "主", baseUrl: "", upstreamProxy: "", maxConcurrency: "0" };
  assert.deepEqual(exports.validateOfficialRouteSettings(draft, [], [], "account"), {
    routeName: "", shortName: "", baseUrl: "", upstreamProxy: "", maxConcurrency: "",
  });
  assert.equal(exports.validateOfficialRouteSettings({ ...draft, routeShortName: " " }, [], [], "account").shortName, "请输入短名称");
});

test("official concurrency accepts zero and unsigned integers without coercing invalid drafts", () => {
  const { exports } = createModuleGraph(new URL("../src/officialRouteSettings.ts", import.meta.url));
  for (const value of ["0", "1", "16", "4294967295", " 4 "]) {
    assert.equal(exports.validateOfficialRouteConcurrency(value), "", value);
  }
  for (const value of ["", " ", "-1", "1.5", "1e3", "0x10", "NaN", "Infinity", "4294967296", "99999999999999999999999"]) {
    assert.notEqual(exports.validateOfficialRouteConcurrency(value), "", value);
  }
});

test("subagent route options preserve a blank long name without changing model IDs", () => {
  const { exports } = createModuleGraph(new URL("../src/subagentModels.ts", import.meta.url));
  const profile = { id: "relay", authMode: "apiKey", name: "", shortName: "主" };
  const state = { officialModels: [], officialModelIds: [], thirdPartyModels: ["shared"] };
  for (const localRouterEnabled of [true, false]) {
    const options = exports.buildSubagentModelOptions({
      profiles: [profile], localRouterEnabled, activeProfileId: "relay",
      selectedModelsByProvider: { relay: ["shared"] }, declaredOfficialModelsByProvider: {},
    }, state, false, { id: "relay", name: "", official: false });
    assert.equal(options[0].routeName, "");
    assert.equal(options[0].routePrefix, "主");
    assert.equal(options[0].value, localRouterEnabled ? "relay/shared" : "shared");
  }
});

test("subagent model groups display only the short name when the long name is blank", () => {
  const heroui = autoStubModule("heroui");
  const graph = createModuleGraph(new URL("../src/components/ModelCombobox.tsx", import.meta.url), {
    stubs: {
      "@heroui/react": new Proxy(heroui, { get: (target, key) => key === "useFilter" ? () => ({ contains: () => true }) : target[key] }),
      "@tabler/icons-react": autoStubModule("icons"),
    },
  });
  const tree = graph.exports.ModelCombobox({
    "aria-label": "模型", value: "relay/shared", onChange: () => {},
    options: [
      { value: "relay/shared", modelId: "shared", label: "shared", routeId: "relay", routeName: "", routePrefix: "主" },
      { value: "backup/shared", modelId: "shared", label: "shared", routeId: "backup", routeName: "备用线路", routePrefix: "备" },
    ],
  });
  const list = collectElements(tree, (element) => Array.isArray(elementProps(element).items))[0];
  assert.deepEqual(elementProps(list).items.map((group) => group.label), ["主", "[备] 备用线路"]);
  assert.equal(elementProps(list).items[0].options[0].id, "relay/shared");
});
