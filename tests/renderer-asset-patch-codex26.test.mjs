import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const patchSource = await readFile(
  new URL("../backend/src/renderer_asset_patch.js", import.meta.url),
  "utf8",
);

const chunk400187Url = "app://-/assets/async/400187.b2bf646938.js";
const chunk992791Url = "app://-/assets/async/992791.40802be9c4.js";

function createPatchHarness(extraGlobals = {}) {
  const logs = [];
  const context = vm.createContext({
    URL,
    __codeyPatchLog: (record) => logs.push(JSON.parse(record)),
    console: { error() {} },
    ...extraGlobals,
  });
  vm.runInContext(patchSource, context);
  return {
    context,
    logs,
    patch(source, url = chunk400187Url) {
      return context.__codeyRendererPatchEntry(url, source);
    },
  };
}

test("renderer hang detection short-circuits Codex 26.1123 if(...) EventLoopBlockRenderer setup", () => {
  const harness = createPatchHarness();
  const source = [
    "function n6(e,ej,eB,eq){var t;",
    "if(t=null==e.authMethod?null:{id:e.userId??void 0,authMethod:e.authMethod,account_id:e.accountId??void 0},ej().setUser(t),e.rendererHangDetectionEnabled){",
    'let e,t,n;!function(e){let t=eB();if(!t)return;t.addIntegration(e)}((t=500,n=!0,{name:"EventLoopBlockRenderer",setEnabled(t){n!==t&&(n=t,e?.())},setup(r){let a={pollInterval:t,anrThreshold:1e3,captureStackTrace:!0};eq(r,a)}}))',
    "}}",
  ].join("");

  const patched = harness.patch(source, chunk400187Url);
  assert.ok(patched, "expected chunk to be patched");
  assert.ok(patched.includes("/*codey-hang-detect-skip*/!1"));
  assert.equal(harness.patch(patched, chunk400187Url), null);
  assert.deepEqual(harness.logs, []);
  new vm.Script(patched);

  const users = [];
  const integrations = [];
  const run = Function(`${patched};return n6`)();
  run(
    { authMethod: "chatgpt", userId: "u-1", accountId: "a-1", rendererHangDetectionEnabled: true },
    () => ({ setUser: (u) => users.push(u) }),
    () => ({ addIntegration: (integration) => integrations.push(integration.name) }),
    () => {},
  );
  assert.equal(users.length, 1);
  assert.equal(users[0].id, "u-1");
  assert.deepEqual(integrations, []);
});

test("sidebar project groups updated_at sort (#31836) handles semicolon-terminated ea.map(...) with projectSortMode", () => {
  const harness = createPatchHarness();
  const source = [
    'const U_KEY="chatgpt-work-flat-project-sidebar-mode-v2",ORDER_KEY="SIDEBAR_PROJECT_THREAD_ORDERS";',
    "function buildSidebar({groups,recencyByKey,chatSortMode:x,projectSortMode:U,mode:K}){",
    "const F=e=>recencyByKey[e]??0;",
    "const eu=new Map(Object.keys(recencyByKey).map(k=>[k,{key:k}]));",
    "const B={},ep=()=>[];",
    'const z=({getRecencyAt:e,items:t,sortMode:r})=>"manual"===r?t.map(i=>i.key):[...t].sort((a,b)=>e(b.key)-e(a.key)).map(i=>i.key);',
    "const R={vJ:(prev,next)=>next};",
    "let ea=groups;",
    "ea=ea.map(e=>{let t=z({getRecencyAt:F,items:e.threadKeys.flatMap(e=>{let t=eu.get(e);return null==t?[]:[t]}),manualThreadIds:B?.[e.projectId]?.threadIds??ep(e),sortMode:U}),n=(0,R.vJ)(e.threadKeys,t);return n===e.threadKeys?e:{...e,threadKeys:n}});let eh=\"connection\"===K?[]:void 0,eg=ea.slice(0,5).flatMap(e=>e.threadKeys);",
    "return{chatSortMode:x,projectSortMode:U,connectionGroups:eh,projectGroups:ea,projectThreadKeys:eg}}",
  ].join("");

  const patched = harness.patch(source, chunk400187Url);
  assert.ok(patched, "expected sidebar chunk to be patched");
  assert.ok(patched.includes("/*codey-project-groups-updated-sort*/"));
  assert.equal(harness.patch(patched, chunk400187Url), null);
  assert.deepEqual(harness.logs, []);
  new vm.Script(patched);

  const buildSidebar = Function(`${patched};return buildSidebar`)();
  const groups = [
    { projectId: "older", threadKeys: ["t-old"] },
    { projectId: "empty-a", threadKeys: [] },
    { projectId: "newest", threadKeys: ["t-mid", "t-latest"] },
    { projectId: "empty-b", threadKeys: [] },
  ];
  const recencyByKey = { "t-old": 100, "t-mid": 250, "t-latest": 900 };

  const updatedSort = buildSidebar({
    groups,
    recencyByKey,
    chatSortMode: "updated_at",
    projectSortMode: "updated_at",
    mode: "project",
  });
  assert.deepEqual(
    updatedSort.projectGroups.map((g) => g.projectId),
    ["newest", "older", "empty-a", "empty-b"],
  );
  assert.deepEqual(updatedSort.projectGroups[0].threadKeys, ["t-latest", "t-mid"]);
  assert.deepEqual(updatedSort.projectThreadKeys, ["t-latest", "t-mid", "t-old"]);

  const manualSort = buildSidebar({
    groups,
    recencyByKey,
    chatSortMode: "manual",
    projectSortMode: "manual",
    mode: "project",
  });
  assert.deepEqual(
    manualSort.projectGroups.map((g) => g.projectId),
    ["older", "empty-a", "newest", "empty-b"],
  );
});

test("bluetooth dictation clock stopped fallback (#63267) matches running state and preserves null/unavailable fallback", async () => {
  const harness = createPatchHarness();
  const source = [
    'const ENDED_ERR="Microphone input ended";',
    "async function evalBluetoothFrame(clockFn,E,e,g,t){",
    "let R=1,A=2,m=!1,o=clockFn,i,f=E>0,O,n={y:p=>p},p={signal:{}},T=()=>clockFn();",
    'let I=R;if(R=A,A=I,m=!1,null!=o){let r=t;if(null==r)t=T(),m=!1;else if(e>=g){let[a,o]=await (0,n.y)(Promise.all([r,T()]),p.signal),s=a===o&&("running"===o||"hands_free"===o);m=s&&E>=3||"number"==typeof a&&"number"==typeof o&&o>a,i="number"==typeof o||"running"===o?o:void 0,t=Promise.resolve(o),s||(E=0),m||(g=e+50)}else m=!1}O=f?"bluetooth_signal_ready":"bluetooth_silence_ready";',
    "return{m,E,O,i}}",
  ].join("");

  const patched = harness.patch(source, chunk992791Url);
  assert.ok(patched, "expected bluetooth chunk to be patched");
  assert.ok(patched.includes("/*codey-bluetooth-clock-stopped-guard*/"));
  assert.equal(harness.patch(patched, chunk992791Url), null);
  assert.deepEqual(harness.logs, []);
  new vm.Script(patched);

  const evalBluetoothFrame = Function(`${patched};return evalBluetoothFrame`)();
  assert.equal(
    (await evalBluetoothFrame(async () => null, 3, 100, 0, Promise.resolve(null))).m,
    true,
    "stopped CoreAudio clock (null) with 3 live frames resolves ready",
  );
  assert.equal(
    (await evalBluetoothFrame(async () => "unavailable", 3, 100, 0, Promise.resolve("unavailable"))).m,
    true,
    "multi-input unavailable status with 3 live frames resolves ready",
  );
  assert.equal(
    (await evalBluetoothFrame(async () => "running", 3, 100, 0, Promise.resolve("running"))).m,
    true,
    "native running fallback with 3 live frames resolves ready",
  );
  assert.equal(
    (await evalBluetoothFrame(async () => "hands_free", 3, 100, 0, Promise.resolve("hands_free"))).m,
    true,
    "hands_free status with 3 live frames resolves ready",
  );
  assert.equal(
    (await evalBluetoothFrame(async () => null, 0, 100, 0, Promise.resolve(null))).m,
    false,
    "stopped clock with silence keeps waiting",
  );
  assert.equal(
    (await evalBluetoothFrame(null, 3, 100, 0, null)).m,
    true,
    "missing clock helper falls back to streak >= 3",
  );
  assert.equal(
    (await evalBluetoothFrame(null, 2, 100, 0, null)).m,
    false,
    "missing clock helper waits until streak >= 3",
  );
});

test("browser sidebar disposer export (#61121) patches without evictConversation and stays idempotent", () => {
  const harness = createPatchHarness();
  const source = [
    "class BrowserSidebarController{",
    "constructor(s){this.removed=[];this.mediaCount=0;this.ownerRoutePathsByConversation=new Map;",
    's.O1.subscribe("browser-sidebar-tab-capture-state",()=>{}),s.O1.subscribe("browser-sidebar-destroy-webview",e=>{this.lastDestroyed=e})}',
    "removeConversationBrowserStateIfEmpty(e){this.ownerRoutePathsByConversation.delete(e)}",
    "removeConversationTabs(e){this.removed.push(e)}",
    "emitMediaChange(){this.mediaCount+=1}}",
    'class DeadRendererEvictor{evictConversation(e,t){switch(t.reason){case"archive":case"archive-notification":return e;default:return null}}}',
  ].join("");

  const patched = harness.patch(source, chunk400187Url);
  assert.ok(patched, "expected browser sidebar chunk to be patched");
  assert.ok(patched.includes("/*codey-browser-sidebar-dispose*/"));
  assert.ok(
    patched.includes(
      "globalThis.__codeyDisposeBrowserSidebarConversation=__id=>{try{this.removeConversationTabs(__id),this.emitMediaChange()}catch{}}",
    ),
  );
  assert.ok(
    !patched.includes('evictConversation(e,t){/*codey-browser-sidebar-dispose*/'),
    "dead evictConversation gate must not be injected",
  );
  assert.equal(harness.patch(patched, chunk400187Url), null);
  assert.deepEqual(harness.logs, []);
  new vm.Script(patched);

  try {
    const { BrowserSidebarController, DeadRendererEvictor } = Function(
      `${patched};return{BrowserSidebarController,DeadRendererEvictor}`,
    )();
    const subscriptions = [];
    const bus = {
      tag: "host-bus",
      subscribe(channel, fn) {
        subscriptions.push({ receiverTag: this.tag, channel, fn });
      },
    };
    const sidebar = new BrowserSidebarController({ O1: bus });
    assert.equal(subscriptions.length, 2);
    assert.equal(subscriptions[1].receiverTag, "host-bus");
    assert.equal(subscriptions[1].channel, "browser-sidebar-destroy-webview");

    const evictor = new DeadRendererEvictor();
    evictor.evictConversation("conv-ignored", { reason: "delete" });
    assert.deepEqual(sidebar.removed, []);

    globalThis.__codeyDisposeBrowserSidebarConversation("conv-deleted");
    assert.deepEqual(sidebar.removed, ["conv-deleted"]);
    assert.equal(sidebar.mediaCount, 1);
  } finally {
    delete globalThis.__codeyDisposeBrowserSidebarConversation;
  }
});
