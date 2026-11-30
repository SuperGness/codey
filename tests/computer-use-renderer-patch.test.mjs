import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const patchSource = await readFile(
  new URL("../backend/src/renderer_asset_patch.js", import.meta.url),
  "utf8",
);

// Mirrors Codex 26.1120 IIEq Computer Use availability hook.
const availabilityFixture = `function evaluateComputerUse({
  enabled = true,
  platform = "macOS",
  isPlatformLoading = false,
  statsigGate = false,
  featureEnabled = true,
  featureLoading = false,
  requirementsAllowed = true,
  requirementsPending = false,
  windowsBetaEnabled = false,
  windowsBetaLoading = false,
} = {}) {
  let A=enabled,S=platform,T=isPlatformLoading,b=statsigGate;
  let w={enabled:featureEnabled,isLoading:featureLoading};
  let P={isLoading:!1};
  let R={allowed:requirementsAllowed,isPending:requirementsPending},N="windows"===S&&!T,k=A&&N;
  let kResp={data:{beta_settings:{windows_computer_use:windowsBetaEnabled}}};
  let x={enabled:k?(kResp?.data?.beta_settings?.windows_computer_use??!1):!0,isLoading:k&&windowsBetaLoading};
  let D=w.isLoading||N&&x.isLoading,M=w.enabled&&(!N||x.enabled),L=A&&(!!P?.isLoading||R.isPending),U=!A||R.allowed;
  let p=function({areRequirementsPending:e,areRequiredFeaturesEnabled:t,enabled:n,isBrowserAndComputerUseAllowed:r,isAnyFeatureLoading:i,isComputerUseGateEnabled:a,isHostCompatiblePlatform:s,isPlatformLoading:o,windowType:l}){return n?"electron"!==l?"window-type-disabled":e?"loading":r?a?o?"loading":s?i?"loading":t?"available":"config-requirement-disabled":"unsupported-platform":"statsig-disabled":"config-requirement-disabled":"disabled"}({areRequirementsPending:L,areRequiredFeaturesEnabled:M,enabled:A,isBrowserAndComputerUseAllowed:U,isAnyFeatureLoading:D,isComputerUseGateEnabled:b,isHostCompatiblePlatform:"macOS"===S||"windows"===S,isPlatformLoading:T,windowType:"electron"});
  return { available: "available" === p, reason: p, queriedWindowsBeta: k };
}
`;

// Mirrors Codex 26.1120 gj() electron-desktop-features-changed dispatcher.
const desktopFeaturesFixture = `function syncDesktopFeatures({
  statsigLoading = false,
  chromeGateSettled = false,
  chromeReason = "statsig-disabled",
  computerUseAvailable = true,
  computerUseLoading = false,
  deferCua = true,
  tinysky = false,
  enforceModelCheck = true,
} = {}) {
  const dispatched = [];
  const t9 = { O1: { dispatchMessage(channel, payload) { dispatched.push({ channel, payload }); } } };
  let o = statsigLoading, c = chromeGateSettled;
  let eo = { isLoading: false, available: false, allowed: true, reason: "statsig-disabled" };
  let ec = { isLoading: false, available: false, allowed: true, reason: chromeReason };
  let ed = { isLoading: computerUseLoading, available: computerUseAvailable, reason: computerUseAvailable ? "available" : "disabled" };
  let ey = { isLoading: false, available: false };
  let ex = { isLoading: false, available: false, reason: "unavailable" };
  let z = "unavailable", D = { status: "allowed" }, eB = { status: "allowed" }, eH = { status: "allowed" };
  let f = false, m = deferCua, Q = tinysky, eI = false, eg = false, ev = enforceModelCheck;
  o||eo.isLoading||ec.isLoading||!c&&"statsig-disabled"===ec.reason||ed.isLoading||ey.isLoading||ex.isLoading||"loading"===z||"loading"===D.status||"loading"===eB.status||"loading"===eH.status||t9.O1.dispatchMessage("electron-desktop-features-changed",{deferCodexAppTools:f,deferCuaTools:m,inAppBrowserUse:eo.available,browserUseTinysky:Q,computerUse:ed.available,computerAudio:ed.available&&eI,computerUseAutoInstall:eg,nodeReplEnforceModelCheck:ev,messages:ey.available});
  return dispatched;
}
`;

function createPatchHarness() {
  const failures = [];
  const context = vm.createContext({
    URL,
    __codeyPatchLog: (record) => failures.push(JSON.parse(record)),
    console: { error() {} },
  });
  context.globalThis = context;
  vm.runInContext(patchSource, context);
  return {
    context,
    failures,
    patch(source, url) {
      return context.__codeyRendererPatchEntry(url, source) ?? source;
    },
  };
}

test("built-in Computer Use availability unlocks macOS and Windows while honoring admin and config blocks", () => {
  const h = createPatchHarness();
  const assetUrl = "app://-/assets/async/49792.d8d33ace73.js";
  const patched = h.patch(availabilityFixture, assetUrl);
  assert.match(patched, /\/\*codey-computer-use-win-beta\*\//);
  assert.match(patched, /\/\*codey-computer-use-gate\*\//);
  assert.equal(h.patch(patched, assetUrl), patched);
  assert.deepEqual(h.failures, []);

  vm.runInContext(patched, h.context);
  const evaluate = h.context.evaluateComputerUse;

  assert.deepEqual(
    JSON.parse(JSON.stringify(evaluate({ platform: "macOS", statsigGate: false }))),
    { available: true, reason: "available", queriedWindowsBeta: false },
  );
  assert.deepEqual(
    JSON.parse(JSON.stringify(evaluate({
      platform: "windows",
      statsigGate: false,
      windowsBetaEnabled: false,
      windowsBetaLoading: true,
    }))),
    { available: true, reason: "available", queriedWindowsBeta: false },
  );
  assert.equal(evaluate({ platform: "linux", statsigGate: true }).reason, "unsupported-platform");
  assert.equal(evaluate({ platform: "macOS", requirementsAllowed: false }).reason, "config-requirement-disabled");
  assert.equal(evaluate({ platform: "macOS", featureEnabled: false }).reason, "config-requirement-disabled");
  assert.equal(evaluate({ platform: "macOS", enabled: false }).reason, "disabled");
});

test("desktop features sync dispatches offline and enables cua_repl for third-party models", () => {
  const h = createPatchHarness();
  const assetUrl = "app://-/assets/async/886197.c743fd93b0.js";
  const patched = h.patch(desktopFeaturesFixture, assetUrl);
  assert.match(patched, /\/\*codey-desktop-features-sync\*\//);
  assert.match(patched, /\/\*codey-cua-features\*\//);
  assert.equal(h.patch(patched, assetUrl), patched);
  assert.deepEqual(h.failures, []);

  vm.runInContext(patched, h.context);
  const sync = h.context.syncDesktopFeatures;

  const offlineDispatched = sync({
    statsigLoading: false,
    chromeGateSettled: false,
    chromeReason: "statsig-disabled",
    computerUseAvailable: true,
    deferCua: true,
    tinysky: false,
    enforceModelCheck: true,
  });
  assert.equal(offlineDispatched.length, 1);
  assert.equal(offlineDispatched[0].channel, "electron-desktop-features-changed");
  assert.equal(offlineDispatched[0].payload.computerUse, true);
  assert.equal(offlineDispatched[0].payload.browserUseTinysky, true);
  assert.equal(offlineDispatched[0].payload.deferCuaTools, false);
  assert.equal(offlineDispatched[0].payload.nodeReplEnforceModelCheck, false);

  assert.equal(sync({ statsigLoading: true }).length, 0);
  assert.equal(sync({ computerUseLoading: true }).length, 0);
});
