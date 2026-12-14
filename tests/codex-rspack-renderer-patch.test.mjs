import assert from "node:assert/strict";
import test from "node:test";
import vm from "node:vm";

import { loadStartupPatchTemplate } from "./helpers/startup-patch.mjs";

// Codex 26.1029 switched to rspack: every asset is a numeric chunk, string
// literals use double quotes, comparisons put the literal first and imports are
// called as `(0,module.export)(...)`. Fixtures mirror those shapes.
const chunkUrl = "app://-/assets/async/24191.589dcc9878.js";

async function installPatch({ disablePet = false } = {}) {
  delete globalThis.__codeyRendererPatchInstalled;
  (0, eval)(await loadStartupPatchTemplate({ disablePet }));
  const logs = [];
  globalThis.__codeyPatchLog = (record) => logs.push(JSON.parse(record));
  return {
    logs,
    patch(source, url = chunkUrl) {
      return globalThis.__codeyRendererPatchEntry(url, source);
    },
  };
}

test.afterEach(() => {
  delete globalThis.__codeyPatchLog;
  delete globalThis.__codeyModelWhitelistPatch;
});

test("rspack view bridge sends through the model route preflight", async () => {
  const { logs, patch } = await installPatch();
  const source = 'const k="codex-message-from-view";function send(e,r,n){r?.sendMessageFromView&&(r.sendMessageFromView(e).catch(t=>{"log-message"!==e.type&&n.push(["Failed to send message from view",e,t])}))}';
  const patched = patch(source);
  assert.ok(patched, "the short-circuit bridge send is rewritten");
  assert.equal(patch(patched), null, "the patch is idempotent");
  const send = Function(`${patched};return send`)();

  const sent = [];
  const bridge = { sendMessageFromView: async (message) => { sent.push(message); } };
  globalThis.__codeyModelWhitelistPatch = {
    rewriteOutgoingMessage: (message) => ({ ...message, routed: true }),
    isBlockedOutgoingMessage: (message) => message.type === "blocked",
    notifyBlockedOutgoingMessage: () => sent.push("blocked-notice"),
    guardDirectBridgeMessage: () => null,
  };
  send({ type: "turn" }, bridge, []);
  send({ type: "blocked" }, bridge, []);
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(sent, [{ type: "turn", routed: true }, "blocked-notice"]);

  const failures = [];
  send({ type: "turn" }, { sendMessageFromView: async () => { throw Error("transport"); } }, failures);
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(failures.length, 1, "transport failures keep the native catch");
  send({ type: "turn" }, undefined, failures);
  assert.deepEqual(logs, []);
});

test("rspack request client keeps route, identity and model result gates in one chunk", async () => {
  const { logs, patch } = await installPatch();
  const source = [
    'class C{async sendRequest(e,t,n){if(null==this.dispatchMessage)throw Error("AppServerRequestClient is missing a message dispatcher");return this.enqueueRequest(e,t,n)}',
    'enqueueRequest(e,t,n,r=t=>{this.dispatchMessage?.("mcp-request",{request:t,hostId:this.hostId,retainResponse:void 0,source:n?.source,timeoutMs:n?.timeoutMs,widget:n?.widget})},i=null,a){if(a?.aborted)return Promise.reject(new DOMException("App-server request cancelled","AbortError"));let s=1;log("mcp_request_enqueued");let{request:o,promise:l}=this.createRequest(e,t,n,i);r(o);return l}',
    'settleRequest(e,t,n,r,i){"completed"===r.type?t.resolve(r.result):t.reject(i),this.emitRequestLifecycleEvent({...r,id:e,endedAtMs:n,hostId:this.hostId,method:t.method})}}',
  ].join("");
  const patched = patch(source);
  for (const marker of [
    "let __codeyRoute=globalThis.__codeyModelWhitelistPatch?.rewriteOutgoingMessage",
    "globalThis.__codeyModelWhitelistPatch?.trackOutgoingMessage",
    "globalThis.__codeyModelWhitelistPatch?.rewriteIncomingResult",
    "globalThis.__codeyModelRequestSourceGateInstalled=true",
  ]) assert.ok(patched.includes(marker), marker);
  assert.equal(patch(patched), null, "the patch is idempotent");
  // Pre-aborted requests reject before running route preflight, and settleRequest rewrites both resolve and lifecycle payload.
  let guardCalled = false;
  const rewriteCalls = [];
  try {
    globalThis.__codeyModelWhitelistPatch = {
      guardOutgoingRequest: () => { guardCalled = true; return null; },
      rewriteIncomingResult: (method, result, hostId) => {
        rewriteCalls.push({ method, result, hostId });
        return { data: [{ id: "rewritten-model" }] };
      },
    };
    const C = Function("log", `${patched};return C`)(() => {});
    const client = new C();
    client.hostId = "local";
    const lifecycleEvents = [];
    client.emitRequestLifecycleEvent = (event) => lifecycleEvents.push(event);
    await assert.rejects(
      client.enqueueRequest("model/list", {}, undefined, undefined, null, { aborted: true }),
      /cancelled/,
    );
    assert.equal(guardCalled, false);
    let resolvedValue = null;
    client.settleRequest(
      "req-1",
      { method: "model/list", resolve: (value) => { resolvedValue = value; }, reject: () => { throw Error("unexpected reject"); } },
      1234,
      { type: "completed", result: { data: [{ id: "native-model" }] } },
      null,
    );
    assert.deepEqual(rewriteCalls, [{ method: "model/list", result: { data: [{ id: "native-model" }] }, hostId: "local" }]);
    assert.deepEqual(resolvedValue, { data: [{ id: "rewritten-model" }] });
    assert.deepEqual(lifecycleEvents, [{
      type: "completed",
      result: { data: [{ id: "rewritten-model" }] },
      id: "req-1",
      endedAtMs: 1234,
      hostId: "local",
      method: "model/list",
    }]);
    let rejectedErr = null;
    const failure = Error("boom");
    client.settleRequest(
      "req-2",
      { method: "model/list", resolve: () => { throw Error("unexpected resolve"); }, reject: (err) => { rejectedErr = err; } },
      1235,
      { type: "failed" },
      failure,
    );
    assert.equal(rejectedErr, failure);
    assert.equal(rewriteCalls.length, 1);
  } finally {
    delete globalThis.__codeyModelWhitelistPatch;
  }
  assert.deepEqual(logs, []);

  // Partial sub-gate mismatch: re-running patch() must not re-inject already applied sibling sub-gates.
  const partial = await installPatch();
  const nativeConsoleError = console.error;
  console.error = () => {};
  try {
    const partialSource = [
      'class C{async sendRequest(e,t,n){if(null==this.dispatchMessage)throw Error("AppServerRequestClient is missing a message dispatcher");return this.enqueueRequest(e,t,n)}',
      'enqueueRequest(e,t,n,r=t=>{this.dispatchMessage?.("mcp-request",{request:t,hostId:this.hostId,retainResponse:void 0,source:n?.source,timeoutMs:n?.timeoutMs,widget:n?.widget})},i=null,a){if(a?.aborted)return Promise.reject(new DOMException("App-server request cancelled","AbortError"));let s=1;log("mcp_request_enqueued");let{request:o,promise:l}=this.createRequest(e,t,n,i);r(o);return l}',
      'settleRequest(e,t){t.resolve(e)}}',
    ].join("");
    const partialUrl = "app://-/assets/async/55123.deadbeef01.js";
    const firstPass = partial.patch(partialSource, partialUrl);
    assert.ok(firstPass);
    assert.equal(firstPass.includes("globalThis.__codeyModelRequestSourceGateInstalled=true"), false);
    assert.equal(firstPass.includes("globalThis.__codeyModelWhitelistPatch?.rewriteIncomingResult"), false);
    const routeMarker = "let __codeyRoute=globalThis.__codeyModelWhitelistPatch?.rewriteOutgoingMessage";
    const trackMarker = "globalThis.__codeyModelWhitelistPatch?.trackOutgoingMessage";
    assert.equal(firstPass.split(routeMarker).length - 1, 1);
    assert.equal(firstPass.split(trackMarker).length - 1, 1);
    assert.equal(partial.patch(firstPass, partialUrl), null, "second pass must not duplicate prior sub-gates");
    assert.equal(firstPass.split(routeMarker).length - 1, 1);
    assert.equal(firstPass.split(trackMarker).length - 1, 1);
    assert.ok(partial.logs.some((entry) => entry.operation === "renderer_patch:app server model result rewrite"));
  } finally {
    console.error = nativeConsoleError;
  }
});

test("rspack request client retains legacy onResult model result rewrite", async () => {
  const { logs, patch } = await installPatch();
  const legacySource = [
    'class C{async sendRequest(e,t,n){if(null==this.dispatchMessage)throw Error("AppServerRequestClient is missing a message dispatcher");return this.enqueueRequest(e,t,n)}',
    'enqueueRequest(e,t,n,r=t=>{this.dispatchMessage?.("mcp-request",{request:t,hostId:this.hostId,retainResponse:void 0,source:n?.source,timeoutMs:n?.timeoutMs,widget:n?.widget})},i=null,a){if(a?.aborted)return Promise.reject(new DOMException("App-server request cancelled","AbortError"));let s=1;log("mcp_request_enqueued");let{request:o,promise:l}=this.createRequest(e,t,n,i);r(o);return l}',
    'onResult(e,t){let r=this.requestPromises.get(e);r.resolve(t),this.emitRequestLifecycleEvent({type:"completed",hostId:this.hostId,method:r.method,id:e})}}',
  ].join("");
  const patched = patch(legacySource);
  for (const marker of [
    "let __codeyRoute=globalThis.__codeyModelWhitelistPatch?.rewriteOutgoingMessage",
    "globalThis.__codeyModelWhitelistPatch?.trackOutgoingMessage",
    "globalThis.__codeyModelWhitelistPatch?.rewriteIncomingResult",
    "globalThis.__codeyModelRequestSourceGateInstalled=true",
  ]) assert.ok(patched.includes(marker), marker);
  assert.equal(patch(patched), null, "legacy onResult patch is idempotent");
  const rewriteCalls = [];
  try {
    globalThis.__codeyModelWhitelistPatch = {
      rewriteIncomingResult: (method, result, hostId) => {
        rewriteCalls.push({ method, result, hostId });
        return { data: [{ id: "rewritten-legacy-model" }] };
      },
    };
    const C = Function("log", `${patched};return C`)(() => {});
    const client = new C();
    client.hostId = "local";
    let resolvedValue = null;
    const lifecycleEvents = [];
    client.requestPromises = new Map([
      ["req-legacy", { method: "model/list", resolve: (value) => { resolvedValue = value; } }],
    ]);
    client.emitRequestLifecycleEvent = (event) => lifecycleEvents.push(event);
    client.onResult("req-legacy", { data: [{ id: "native-legacy-model" }] });
    assert.deepEqual(rewriteCalls, [{ method: "model/list", result: { data: [{ id: "native-legacy-model" }] }, hostId: "local" }]);
    assert.deepEqual(resolvedValue, { data: [{ id: "rewritten-legacy-model" }] });
    assert.deepEqual(lifecycleEvents, [{ type: "completed", hostId: "local", method: "model/list", id: "req-legacy" }]);
  } finally {
    delete globalThis.__codeyModelWhitelistPatch;
  }
  assert.deepEqual(logs, []);
});

test("rspack hosted manager marker follows reversed null checks", async () => {
  const { logs, patch } = await installPatch();
  const hosted = 'function E(e){let O=v.appServices.appServerManagers;if(null==O)throw Error("Desktop host did not provide its AppServerManager service");return O.dup()}';
  const hostedPatched = patch(hosted);
  delete globalThis.__codeyAppServerManagerHosted;
  const connect = Function("v", `${hostedPatched};return E`);
  assert.throws(() => connect({ appServices: {} })(), /did not provide/);
  assert.equal(globalThis.__codeyAppServerManagerHosted, undefined);
  assert.equal(connect({ appServices: { appServerManagers: { dup: () => "dup" } } })(), "dup");
  assert.equal(globalThis.__codeyAppServerManagerHosted, true);
  delete globalThis.__codeyAppServerManagerHosted;
  assert.deepEqual(logs, []);
});

test("rspack service tier gates grant tiers declared by the model catalog", async () => {
  const { logs, patch } = await installPatch();
  const access = 'let o="default";function i(e){let t=e.requirements?.featureRequirements;return{ultrafast:"supportsIndependentSpeedModes"in e?t?.ultrafast_mode!==!1:!1}}function s(e,t){if(null==e||e===o)return!0;if(null==t)return!1;let n=l(e);return"flex"===e||t[n??"fast"]}function l(e){return e}';
  const patchedAccess = patch(access);
  assert.equal(patch(patchedAccess), null, "the service tier access patch is idempotent");
  const accessCheck = Function(`${patchedAccess};return s`)();
  assert.equal(accessCheck("fast", { fast: false }), true);
  assert.equal(accessCheck("ultrafast", null), true);

  const state = 'function U(c,_,p,g,h,s,r,n){let t,a,u;let{data:m,isPending:x}=n(s.b9,t),b=!!_?.isLoading||g&&x;c[3]!==m||c[4]!==b||c[5]!==g?(a=g&&!b&&null!=m?(0,r.W6)(m):null,c[3]=m,c[4]=b,c[5]=g,c[6]=a):a=c[6];let y=a;return c[7]!==b||c[8]!==y?(u={serviceTierAccess:y,isLoading:b},c[7]=b,c[8]=y,c[9]=u):u=c[9],u}';
  const patchedState = patch(state);
  assert.equal(patch(patchedState), null, "the service tier state patch is idempotent");
  const hook = Function(`${patchedState};return U`)();
  const result = hook([], { isLoading: false }, null, false, null, {}, { W6: () => "native" }, () => ({ data: null, isPending: false }));
  assert.deepEqual({ ...result.serviceTierAccess }, { fast: true, ultrafast: true }, "API key logins keep the speed control");
  assert.deepEqual(logs, []);
});

test("rspack Ultra reasoning gate unlocks custom providers from computed local flag", async () => {
  const { logs, patch } = await installPatch();
  const source = 'const q=({hostId:l,includeUltraReasoningEffort:r=!0,limit:i,teamCatalog:d},{get:h,queryClient:g})=>{let E=(0,p.cc)(l,d),W=r&&h(M.JW,"1186680773");return{queryKey:[l],select:()=>({includeUltraReasoningEffort:W,isCustomModelProvider:E})}};';
  const patched = patch(source);
  assert.match(patched, /W=r&&\(E\|\|h\(M\.JW,"1186680773"\)\)/);
  const query = Function("p", "M", `${patched};return q`)(
    { cc: (_host, custom) => Boolean(custom) },
    { JW: "gate" },
  );
  const get = () => false;
  assert.equal(query({ hostId: "local", includeUltraReasoningEffort: true, teamCatalog: true }, { get }).select().includeUltraReasoningEffort, true);
  assert.equal(query({ hostId: "local", includeUltraReasoningEffort: true, teamCatalog: false }, { get }).select().includeUltraReasoningEffort, false);
  assert.equal(query({ hostId: "local", includeUltraReasoningEffort: false, teamCatalog: true }, { get }).select().includeUltraReasoningEffort, false);

  // Host services chunk passes the Ultra gate into dynamic tools without a teamCatalog model query; leave it untouched.
  const hostServicesSource = [
    "function Hs(t,e,c){return Sm({hostId:e.hostId,includeUltraReasoningEffort:Kl(t,`1186680773`),",
    "isAuthLoading:c.isLoading,isCustomModelProvider:e.isCustomModelProvider})}",
  ].join("");
  assert.equal(
    patch(hostServicesSource, "app://-/assets/async/49792.d8d33ace73.js"),
    null,
  );
  assert.deepEqual(logs, [], "a gate argument without the catalog query is not a drift");
});

test("rspack hosted model/list query rewrites local catalog replies before caching", async () => {
  const { logs, patch } = await installPatch();
  const source = [
    'const q=({additionalAvailableModels:e,authMethod:t,hostId:l,includeUltraReasoningEffort:r=!0,limit:i,teamCatalog:d,conversationId:f},{get:h,queryClient:g,scope:v})=>{',
    'let E=(0,p.cc)(l,d),W=r&&h(M.JW,"1186680773");',
    'return{queryKey:["models","list",l],queryFn:async({queryKey:e,signal:t})=>{',
    'let r=(0,u.V)(v,l),o=[],a=null;',
    'do{t.throwIfAborted();let e=await r.sendRequest("model/list",{modelProvider:void 0,includeHidden:!0,cursor:a,limit:i??100},{priority:"interactive"});',
    'if(null!=i)return e;o.push(...e.data),a=e.nextCursor}while(null!=a)return{data:o,nextCursor:null}},',
    'select:({data:n})=>({models:n,includeUltraReasoningEffort:W,isCustomModelProvider:E})}};',
  ].join("");
  const patched = patch(source);
  assert.ok(patched?.includes("/*codey-hosted-model-list*/"));
  assert.equal(patch(patched), null, "hosted model/list query patch is idempotent");

  const rewrites = [];
  globalThis.__codeyModelWhitelistPatch = {
    rewriteIncomingResult: (method, value, hostId) => {
      rewrites.push({ method, hostId, count: value.data.length });
      return hostId === "local"
        ? { ...value, data: value.data.map((entry) => ({ ...entry, displayName: `[plus] ${entry.model}` })) }
        : value;
    },
  };
  let pages = [
    { data: [{ model: "gpt-6.2-sol", displayName: "GPT-6.2-Sol" }], nextCursor: "c2" },
    { data: [{ model: "gpt-6-luna", displayName: "GPT-6-Luna" }], nextCursor: null },
  ];
  const makeQuery = Function("p", "M", "u", `${patched};return q`)(
    { cc: () => true },
    { JW: "gate" },
    {
      V: () => ({
        sendRequest: async () => pages.shift(),
      }),
    },
  );
  const signal = { throwIfAborted() {} };

  const paginated = await makeQuery({ hostId: "local", limit: null, teamCatalog: null }, { get: () => false }).queryFn({ queryKey: ["models", "list"], signal });
  assert.deepEqual(paginated.data.map((m) => m.displayName), ["[plus] gpt-6.2-sol", "[plus] gpt-6-luna"]);
  assert.deepEqual(rewrites, [{ method: "model/list", hostId: "local", count: 2 }]);

  pages = [{ data: [{ model: "gpt-6.2-sol", displayName: "GPT-6.2-Sol" }], nextCursor: null }];
  const singlePage = await makeQuery({ hostId: "local", limit: 100, teamCatalog: null }, { get: () => false }).queryFn({ queryKey: ["models", "list"], signal });
  assert.deepEqual(singlePage.data.map((m) => m.displayName), ["[plus] gpt-6.2-sol"]);

  pages = [{ data: [{ model: "gpt-6.2-sol", displayName: "GPT-6.2-Sol" }], nextCursor: null }];
  const teamResult = await makeQuery({ hostId: "local", limit: 100, teamCatalog: "team-1" }, { get: () => false }).queryFn({ queryKey: ["models", "list"], signal });
  assert.deepEqual(teamResult.data.map((m) => m.displayName), ["GPT-6.2-Sol"], "team catalog queries are left untouched");
  assert.equal(rewrites.length, 2);
  assert.deepEqual(logs, []);
});

test("rspack 26.1204 Ultra reasoning and hosted model/list gates work without isCustomModelProvider", async () => {
  const { logs, patch } = await installPatch();
  const url = "app://-/assets/async/130707.947216d3b0.js";
  const source = [
    'const q=({additionalAvailableModels:e,authMethod:t,enabledReasoningEfforts:n,hostId:r,includeUltraReasoningEffort:o=!0,limit:l,teamCatalog:a,conversationId:d},{get:m,queryClient:p,scope:h})=>{',
    'let{data:g}=m(S.I2,r,{enabled:!1}),w=null==g?null:(0,f.Y$)(g.config),M=null==d||null!=a?void 0:d.provider,T=null==M&&(0,f.cc)(w),L="string"==typeof w?.model_catalog_json?w.model_catalog_json:null,z=o&&m(j.JW,"1186680773");',
    'return{queryKey:["models","list",r],queryFn:async({queryKey:e,signal:t})=>{',
    'let o=(0,s.V)(h,r),i=[],a=null;',
    'do{t.throwIfAborted();let e=await o.sendRequest("model/list",{modelProvider:M,includeHidden:!0,cursor:a,limit:l??100},{priority:"interactive"});',
    'if(null!=l)return e;i.push(...e.data),a=e.nextCursor}while(null!=a)return{data:i,nextCursor:null}},',
    'select:({data:n,isTeamCatalog:r=!1})=>({includeUltraReasoningEffort:z,models:n,isTeamCatalog:r})}};',
  ].join("");
  const patched = patch(source, url);
  assert.ok(patched?.includes("/*codey-third-party-ultra*/"));
  assert.ok(patched?.includes("/*codey-hosted-model-list*/"));
  assert.equal(patch(patched, url), null, "26.1204 model/list + ultra patch is idempotent");
  assert.deepEqual(logs, []);

  const rewrites = [];
  globalThis.__codeyModelWhitelistPatch = {
    rewriteIncomingResult: (method, value, hostId) => {
      rewrites.push({ method, hostId, count: value.data.length });
      return { ...value, data: value.data.map((entry) => ({ ...entry, displayName: `[custom] ${entry.model}` })) };
    },
  };
  let pages = [{ data: [{ model: "gpt-6.2-sol", displayName: "GPT-6.2-Sol" }], nextCursor: null }];
  const makeQuery = Function("S", "f", "j", "s", `${patched};return q`)(
    { I2: "cfgAtom" },
    { Y$: (cfg) => cfg, cc: (cfg) => Boolean(cfg?.custom) },
    { JW: "gate" },
    { V: () => ({ sendRequest: async () => pages.shift() }) },
  );
  const makeGet = ({ customCfg = false, gateVal = false } = {}) => (atom) =>
    atom === "cfgAtom" ? { data: { config: { custom: customCfg } } } : gateVal;

  assert.equal(
    makeQuery({ hostId: "local", includeUltraReasoningEffort: true, teamCatalog: null, conversationId: { provider: "codey_router" } }, { get: makeGet() }).select({ data: [] }).includeUltraReasoningEffort,
    true,
    "thread custom modelProvider unlocks Ultra",
  );
  assert.equal(
    makeQuery({ hostId: "local", includeUltraReasoningEffort: true, teamCatalog: null, conversationId: null }, { get: makeGet({ customCfg: true }) }).select({ data: [] }).includeUltraReasoningEffort,
    true,
    "config custom provider unlocks Ultra",
  );
  assert.equal(
    makeQuery({ hostId: "local", includeUltraReasoningEffort: true, teamCatalog: null, conversationId: null }, { get: makeGet({ customCfg: false, gateVal: false }) }).select({ data: [] }).includeUltraReasoningEffort,
    false,
    "official provider still obeys Statsig gate",
  );
  assert.equal(
    makeQuery({ hostId: "local", includeUltraReasoningEffort: false, teamCatalog: null, conversationId: { provider: "codey_router" } }, { get: makeGet({ customCfg: true, gateVal: true }) }).select({ data: [] }).includeUltraReasoningEffort,
    false,
    "explicit includeUltraReasoningEffort=false is respected",
  );

  const signal = { throwIfAborted() {} };
  const localRes = await makeQuery({ hostId: "local", limit: null, teamCatalog: null, conversationId: null }, { get: makeGet() }).queryFn({ queryKey: ["models", "list"], signal });
  assert.deepEqual(localRes.data.map((m) => m.displayName), ["[custom] gpt-6.2-sol"]);

  pages = [{ data: [{ model: "gpt-6.2-sol", displayName: "GPT-6.2-Sol" }], nextCursor: null }];
  const teamRes = await makeQuery({ hostId: "local", limit: 100, teamCatalog: "team-1", conversationId: null }, { get: makeGet() }).queryFn({ queryKey: ["models", "list"], signal });
  assert.deepEqual(teamRes.data.map((m) => m.displayName), ["GPT-6.2-Sol"], "teamCatalog skips rewrite");
  assert.equal(rewrites.length, 1);
  assert.deepEqual(logs, []);
});

test("rspack telemetry patches skip heartbeat snapshots and interaction sampling", async () => {
  const { logs, patch } = await installPatch();
  const snapshot = 'async function h(e,t){switch(e.type){case"electron-app-state-snapshot-request":{let a=await t.collectAppStateSnapshot(e.hostId,e.reason);if(null==a)break;t.dispatchMessage("electron-app-state-snapshot-response",{requestId:e.requestId,snapshot:a});break}default:return"other"}return"replied"}';
  const patchedSnapshot = patch(snapshot);
  assert.equal(patch(patchedSnapshot), null, "the heartbeat snapshot patch is idempotent");
  const handle = Function(`${patchedSnapshot};return h`)();
  const calls = [];
  const host = { collectAppStateSnapshot: async (...args) => (calls.push(args), {}), dispatchMessage: (...args) => calls.push(args) };
  assert.equal(await handle({ type: "electron-app-state-snapshot-request", hostId: "local", reason: "heartbeat" }, host), "replied");
  assert.deepEqual(calls, [], "the 30 s heartbeat no longer collects a snapshot");
  await handle({ type: "electron-app-state-snapshot-request", hostId: "local", reason: "feedback" }, host);
  assert.equal(calls.length, 2, "other diagnostic reasons still reply");

  const interactions = 'class R{constructor(){this.activeInteractions=new Map}begin(E,n){return{cpuSampling:"dropped"===E||!0===n.backfilled?null:this.beginCpuSampling()}}beginCpuSampling(){return"sampling"}ensureHeartbeat(){null==this.heartbeatTimer&&(this.heartbeatTimer=setInterval(()=>{let e=this.now(),t=this.wallNow();for(let n of this.activeInteractions.values())this.recordHeartbeat(n,e,t)},1e3))}}';
  const Recorder = Function(`${patch(interactions)};return R`)();
  const recorder = new Recorder();
  assert.equal(recorder.begin("sampled", {}).cpuSampling, null);
  recorder.ensureHeartbeat();
  assert.equal(recorder.heartbeatTimer, undefined, "no 1 Hz heartbeat timer is started");
  assert.deepEqual(logs, []);
});



test("rspack draft defaults patch the split factory and every settings hook chunk", async () => {
  const { logs, patch } = await installPatch();
  const factory = 'let c=(0,a.createContext)(void 0),p=(0,i.bD)(l.u,e=>({isManuallyChanged:!1,modelSettings:null,serviceTier:null}));function h(e){return{isNewThreadDraft:e}}';
  const factoryPatched = patch(factory);
  const makeDraft = Function("a", "i", "l", `${factoryPatched};return p`)(
    { createContext: () => null },
    { bD: (_atom, create) => create },
    { u: null },
  );
  assert.deepEqual(makeDraft(), { isManuallyChanged: false, modelSettings: null, serviceTier: { value: "default" } });

  const hook = [
    'let s={modelSettingsPersistAsDefault:!0};function ed(e){var t,n;let r,a,p=(0,l.c)(22),{hostId:m,managedNewThreadModelSettings:M,draftModelSettings:D,isNewThreadDraft:T}=e,P=void 0!==T&&T,',
    'ey=(0,et.Zw)({userSavedModelString:"saved",userSavedReasoningEffort:"high",listModelsData:{models:[{model:"saved"}]}});',
    "return ey}function after(){return{isManuallyChanged:!0}}",
  ].join("");
  const hookPatched = patch(hook, "app://-/assets/async/328669.bfa87d955e.js");
  assert.equal(patch(hookPatched, "app://-/assets/async/328669.bfa87d955e.js"), null, "the patch is idempotent");
  const settingsHook = Function("l", "et", `${hookPatched};return ed`)(
    { c: () => [] },
    { Zw: ({ userSavedModelString: model, userSavedReasoningEffort: reasoningEffort }) => ({ model, reasoningEffort }) },
  );
  assert.equal(settingsHook({ isNewThreadDraft: true }).reasoningEffort, "medium", "a fresh draft starts at medium");
  assert.equal(settingsHook({ isNewThreadDraft: false }).reasoningEffort, "high", "existing threads keep the saved effort");
  assert.equal(settingsHook({ isNewThreadDraft: true, draftModelSettings: { model: "x" } }).reasoningEffort, "high", "manual draft choices are kept");
  assert.equal(settingsHook({ isNewThreadDraft: true, managedNewThreadModelSettings: {} }).reasoningEffort, "high", "managed settings are kept");
  assert.deepEqual(logs, []);
});

test("unrelated rspack chunks are skipped by the patch anchors", async () => {
  const { logs, patch } = await installPatch();
  assert.equal(patch('export const __rspack_esm_id=1;export const __webpack_modules__={a(e,t){t.A="icon"}};'), null);
  assert.deepEqual(logs, []);
});

test("rspack stylesheet assets rewrite data-state :has() rules without touching unrelated css", async () => {
  const { logs, patch } = await installPatch();
  const mainCss = [
    ".group-has-\\[\\[data-state\\=open\\]\\]\\:opacity-100:is(:where(.group):has([data-state=open]) *){opacity:1}",
    ".group-has-\\[\\[data-state\\=open\\]\\]\\/project-source\\:opacity-100:is(:where(.group\\/project-source):has([data-state=open]) *){opacity:1}",
    ":where(.threadCard-Zx98Ab > *):has([data-state=open]){content-visibility:visible}",
    ".has-\\[\\[data-state\\=open\\]\\]\\:opacity-100:has([data-state=open]){opacity:1}",
    ".has-\\[button\\[data-state\\=open\\]\\]\\:opacity-100:has(:is(button[data-state=open])){opacity:1}",
  ].join("");
  const patchedMain = patch(mainCss, "app://-/assets/async/e77f816560c6.css");
  assert.ok(patchedMain, "hashed async stylesheet should be patched");
  assert.doesNotMatch(patchedMain, /:has\([^)]*data-state/);
  assert.match(patchedMain, /:where\(\.group\)\[data-codey-open-within\]/);
  assert.match(patchedMain, /:where\(\.group\\\/project-source\)\[data-codey-open-within\]/);
  assert.match(patchedMain, /\.has-\\\[\\\[data-state\\=open\\\]\\\]\\:opacity-100\[data-codey-open-within\]/);
  assert.match(patchedMain, /\.has-\\\[button\\\[data-state\\=open\\\]\\\]\\:opacity-100\[data-codey-open-within\]/);
  const markerMatch = patchedMain.match(
    /:root\{--codey-css-open-state-has-patched:1;--codey-open-within-classes:"([^"]+)"\}/,
  );
  assert.ok(markerMatch, "patched stylesheet emits open-within class metadata");
  const harvestedClasses = JSON.parse(decodeURIComponent(markerMatch[1]));
  assert.deepEqual(harvestedClasses.d, ["threadCard-Zx98Ab"]);
  assert.deepEqual(
    harvestedClasses.a.sort(),
    ["group", "group/project-source", "has-[[data-state=open]]:opacity-100", "threadCard-Zx98Ab"],
  );
  assert.deepEqual(
    harvestedClasses.b,
    ["has-[button[data-state=open]]:opacity-100"],
  );
  assert.equal(
    patch(patchedMain, "app://-/assets/async/e77f816560c6.css"),
    null,
    "patched stylesheet is idempotent",
  );

  assert.equal(
    patch(".plain{color:red}[data-state=open]{opacity:1}", "app://-/assets/async/9012f383f623.css"),
    null,
    "stylesheets without :has(...data-state...) pass through unchanged",
  );
  assert.equal(
    patch(mainCss, "app://-/assets/unhashed.css"),
    null,
    "unhashed css urls are ignored",
  );
  assert.deepEqual(logs, []);
});

test("rspack CheckoutPersonalWebviewHost skips background prewarm and renders only presented checkout", async () => {
  const { logs, patch } = await installPatch();
  const source = [
    'const r={c:(n)=>Array(n).fill(Symbol.for("react.memo_cache_sentinel"))},a={Fragment:"Fragment",jsx:(type,props,key)=>({type,props,key}),jsxs:(type,props,key)=>({type,props,key})},v={O1:{dispatchMessage(){}}};',
    'function M(searchArg,useCheckout,useCredit){let s=(0,r.c)(10),W=searchArg,N=useCheckout,z=useCredit,v="https://chatgpt.com",R="u1",k="a1";let F=JSON.stringify([R,k,v]),G=null!=W||N||z;return(0,a.jsx)(A,{chatGptOrigin:v,enabled:G,search:W},F)}',
    'function A(e){let u=(0,r.c)(15),{chatGptOrigin:c,enabled:d,search:h}=e,m="part",f="prewarm=1";if(v.O1.dispatchMessage("checkout-webview-presentation-changed",{partition:m,url:h}),!d)return null;let i=(0,a.jsx)("div",{"aria-hidden":!0,inert:!0,className:"pointer-events-none invisible fixed inset-0",children:(0,a.jsx)(W,{isPrewarm:!0,partition:m,search:f})}),l=null==h?null:(0,a.jsx)("div",{className:"fixed inset-0 z-30",children:(0,a.jsx)(W,{partition:m,search:h},h)});return(0,a.jsxs)(a.Fragment,{children:[i,l]})}',
    'function W(props){return props}',
  ].join("");
  const url = "app://-/assets/async/162421.5b98cfa6cf.js";
  const patched = patch(source, url);
  assert.ok(patched, "CheckoutPersonalWebviewHost chunk should be patched");
  assert.ok(patched.includes("/*codey-personal-checkout-prewarm*/"));
  assert.equal(patch(patched, url), null, "the patch is idempotent");
  const { M, A } = Function(`${patched};return{M,A}`)();
  const hiddenHost = M(null, true, true);
  assert.equal(hiddenHost.props.enabled, false, "embedded checkout experiments no longer enable background prewarm");
  assert.equal(A(hiddenHost.props), null, "disabled host mounts nothing");

  const activeHost = M("?accountId=personal&url=https%3A%2F%2Fchatgpt.com%2F%23pricing", true, true);
  assert.equal(activeHost.props.enabled, true, "explicit checkout navigation still enables the host");
  const rendered = A(activeHost.props);
  assert.equal(rendered.props.children[0], null, "hidden isPrewarm webview wrapper is skipped");
  assert.equal(rendered.props.children[1].props.children.props.search, activeHost.props.search, "presented checkout webview still renders");
  assert.deepEqual(logs, []);
});

test("rspack performance gates cap pierre workers and skip orbit preload, route prefetch, LoAF observers, and pending sampler", async () => {
  const { logs, patch } = await installPatch();

  // 1. Pierre syntax highlight worker pool: poolSize 2/4 -> 1 and totalASTLRUCacheSize 100 -> 32; Shiki tokenizeTimeLimit 0 -> 250.
  const pierreUrl = "app://-/assets/async/660852.c4b8f73f76.js";
  const pierreSource = "function k(){return{}}function render(){let t={workerFactory:k,poolSize:2,totalASTLRUCacheSize:100};return t}";
  const patchedPierre = patch(pierreSource, pierreUrl);
  assert.ok(patchedPierre?.includes("/*codey-pierre-pool-size*/1"));
  assert.equal(patch(patchedPierre, pierreUrl), null);
  const pierreCfg = Function(`${patchedPierre};return render()`)();
  assert.equal(pierreCfg.poolSize, 1);
  assert.equal(pierreCfg.totalASTLRUCacheSize, 32);
  assert.equal(
    patch("function k(){return{}}function render(){let t={workerFactory:k,poolSize:1,totalASTLRUCacheSize:32};return t}", pierreUrl),
    null,
  );

  for (const [shikiUrl, shikiSource] of [
    [
      "app://-/assets/async/625546.e2f9da89f8.js",
      'function K(e,t,i,n){return{lang:e,..."string"==typeof t?{theme:t}:{themes:t},defaultColor:!1,cssVariablePrefix:(0,n.D)("token"),tokenizeMaxLineLength:i,tokenizeTimeLimit:0}}',
    ],
    [
      "app://-/assets/async/76322.eaa934f410.js",
      'function K(e,t,i,N){return{lang:e,..."string"==typeof t?{theme:t}:{themes:t},defaultColor:!1,cssVariablePrefix:N("token"),tokenizeMaxLineLength:i,tokenizeTimeLimit:0}}',
    ],
  ]) {
    const patchedShiki = patch(shikiSource, shikiUrl);
    assert.ok(patchedShiki?.includes("/*codey-shiki-tokenize-time-limit*/250"), shikiUrl);
    assert.equal(patch(patchedShiki, shikiUrl), null);
    const opts = Function(
      `${patchedShiki};return K("ts","dark",20000,Object.assign((s)=>s,{D:(s)=>s}))`,
    )();
    assert.equal(opts.tokenizeTimeLimit, 250);
  }

  // 2. Orbit character preload iframe: d() becomes a callable no-op while preserving Oz/iE.
  const orbitUrl = "app://-/assets/async/198194.4d5c9b6c90.js";
  const orbitSource = 'var o={a:()=>"/frame.html"},c={prefetch(){spy.prefetch+=1}},s={s(){spy.s+=1}},l=!1,a={d(_t,_e,exports){exports.Oz=function(){d(),(0,s.s)()},exports.iE=d}};function d(){let e=(0,o.a)();if("u"<typeof document||null==e||(c.prefetch(),l))return;l=!0;let t=document.createElement("iframe"),a=new URL(e,document.baseURI);a.searchParams.set("preload",""),t.src=a.href,t.hidden=!0,t.setAttribute("sandbox","allow-scripts allow-same-origin"),t.allow="cross-origin-isolated";let n=new AbortController,r=window.setTimeout(i,3e4);function i(){window.clearTimeout(r),n.abort(),t.remove()}window.addEventListener("message",e=>{e.source===t.contentWindow&&e.origin===window.location.origin&&"orbit-character-preloaded"===e.data&&i()},{signal:n.signal}),window.addEventListener("pagehide",i,{once:!0,signal:n.signal}),document.body.append(t)}const out={};a.d(null,null,out);';
  const patchedOrbit = patch(orbitSource, orbitUrl);
  assert.ok(patchedOrbit?.includes("/*codey-orbit-preload-skip*/"));
  assert.equal(patch(patchedOrbit, orbitUrl), null);
  const appended = [];
  const spy = { prefetch: 0, s: 0 };
  const api = Function(
    "spy",
    "document",
    "window",
    `${patchedOrbit};return out`,
  )(
    spy,
    { baseURI: "https://example.invalid/", createElement: () => ({}), body: { append: (el) => appended.push(el) } },
    { setTimeout: () => 1, clearTimeout() {}, addEventListener() {}, location: { origin: "https://example.invalid" } },
  );
  api.Oz();
  api.iE();
  assert.equal(spy.prefetch, 0);
  assert.equal(spy.s, 1);
  assert.equal(appended.length, 0);

  // 3. Startup secondary route prefetch: e_() becomes a no-op even across >2000 chars and arrow `.then(()=>t("..."))`.
  const prefetchUrl = "app://-/assets/async/55935.5583618e49.js";
  const prefetchPadding = "t.e(100).catch(()=>void 0);".repeat(90);
  assert.ok(prefetchPadding.length > 2000);
  const prefetchSource = `function e_(){ea.x.prefetch(),function(){for(let e of(O.B.prefetch(),["general-settings","appearance","keyboard-shortcuts"]))(0,en.OU)(e).catch(()=>void 0);${prefetchPadding}Promise.all([t.e(1),t.e(2)]).then(()=>t("njHN")).catch(()=>void 0)}()}`;
  const patchedPrefetch = patch(prefetchSource, prefetchUrl);
  assert.ok(patchedPrefetch?.includes("/*codey-startup-prefetch-skip*/"));
  assert.equal(patch(patchedPrefetch, prefetchUrl), null);
  let prefetchCalls = 0;
  Function("ea", "O", "en", "t", `${patchedPrefetch};e_();`)(
    { x: { prefetch() { prefetchCalls += 1; } } },
    { B: { prefetch() { prefetchCalls += 1; } } },
    { OU: async () => { prefetchCalls += 1; } },
    Object.assign(() => { prefetchCalls += 1; }, { e() { prefetchCalls += 1; return Promise.resolve(); }, bind() {} }),
  );
  assert.equal(prefetchCalls, 0);

  // 4. Orbit navigation startup prefetch: effect body becomes a no-op while preserving hook slots.
  const orbitNavSource = 'function e_(){ea.x.prefetch(),function(){for(let e of(O.B.prefetch(),["general-settings","appearance","keyboard-shortcuts"]))(0,en.OU)(e).catch(()=>void 0);Promise.all([t.e(1)]).then(t.bind(t,"njHN")).catch(()=>void 0)}()}function run(eU,l,c,b,n,V){let O,H;let eZ=(0,l._U)(c.G,{name:"orbit.navigation"})?.isCapable;eU[18]!==eZ?(O=()=>{eZ&&(b.$O.prefetch(),n.e(271496).then(n.bind(n,"gjBn")).catch(()=>void 0),(0,V.Wy)().catch(()=>void 0))},H=[eZ],eU[18]=eZ,eU[19]=O,eU[20]=H):(O=eU[19],H=eU[20]);O();return H}';
  const patchedOrbitNav = patch(orbitNavSource, "app://-/assets/async/554595.c9f05dac4c.js");
  assert.ok(patchedOrbitNav?.includes("/*codey-orbit-nav-prefetch-skip*/"));
  assert.ok(patchedOrbitNav?.includes("/*codey-startup-prefetch-skip*/"));
  assert.equal(patch(patchedOrbitNav, "app://-/assets/async/554595.c9f05dac4c.js"), null);
  let orbitNavCalls = 0;
  const orbitDeps = Function(`${patchedOrbitNav};return run`)()(
    Array(25).fill(Symbol.for("react.memo_cache_sentinel")),
    { _U: () => ({ isCapable: true }) },
    { G: {} },
    { $O: { prefetch() { orbitNavCalls += 1; } } },
    { e() { orbitNavCalls += 1; return Promise.resolve(); }, bind() {} },
    { Wy: async () => { orbitNavCalls += 1; } },
  );
  assert.equal(orbitNavCalls, 0);
  assert.deepEqual(orbitDeps, [true]);

  // 5. Frame gap / event observer (jgoj): Z() returns inert handle without starting rAF or PerformanceObserver.
  const frameGapUrl = "app://-/assets/async/366996.9782070574.js";
  const frameGapSource = 'let i,r,o,a=new Set;function s(e,t){return new PerformanceObserver(t)}function l(e){for(let t of e)if(t instanceof PerformanceEventTiming&&t.interactionId>0)return}function c(){}function u(){r=requestAnimationFrame(u)}const mod={R:s,Z:function(e){return 0===a.size&&(i=s("event",l),document.addEventListener("visibilitychange",u),u()),a.add(e),{eventsSupported:null!=i,stop:()=>{a.has(e)&&(null!=i&&l(i.takeRecords()),a.delete(e),0===a.size&&(i?.disconnect(),i=void 0,document.removeEventListener("visibilitychange",u),c()))}}}};const cfg={durationThreshold:16};';
  const patchedFrameGap = patch(frameGapSource, frameGapUrl);
  assert.ok(patchedFrameGap?.includes("/*codey-frame-gap-observer-skip*/"));
  assert.equal(patch(patchedFrameGap, frameGapUrl), null);
  let rafCalls = 0;
  let poCalls = 0;
  const frameGapMod = Function("PerformanceObserver", "requestAnimationFrame", "document", `${patchedFrameGap};return mod`)(
    class { constructor() { poCalls += 1; } },
    () => { rafCalls += 1; return 1; },
    { addEventListener() { rafCalls += 1; }, removeEventListener() {} },
  );
  const handle = frameGapMod.Z({ event() {}, frame() {} });
  assert.equal(handle.eventsSupported, false);
  assert.doesNotThrow(() => handle.stop());
  assert.equal(rafCalls, 0);
  assert.equal(poCalls, 0);

  // 6. Startup event observer (HPUJ): skips 30s 16ms PerformanceObserver while preserving deadline lifecycle.
  const startupEventSource = 'class Startup{constructor(){this.interactions={supported:!1};try{"u">typeof PerformanceObserver&&PerformanceObserver.supportedEntryTypes?.includes("event")&&(this.eventObserver=new PerformanceObserver(e=>this.addEvents(e.getEntries())),this.eventObserver.observe({type:"event",buffered:!0,durationThreshold:16}),this.interactions.supported=!0)}catch{this.eventObserver?.disconnect(),this.eventObserver=void 0}this.deadline=1}}';
  const patchedStartupEvent = patch(startupEventSource, frameGapUrl);
  assert.ok(patchedStartupEvent?.includes("/*codey-startup-event-observer-skip*/"));
  assert.equal(patch(patchedStartupEvent, frameGapUrl), null);
  let startupPoCalls = 0;
  const Startup = Function("PerformanceObserver", `${patchedStartupEvent};return Startup`)(
    Object.assign(class { constructor() { startupPoCalls += 1; } observe() {} }, { supportedEntryTypes: ["event"] }),
  );
  const startup = new Startup();
  assert.equal(startup.deadline, 1);
  assert.equal(startup.interactions.supported, false);
  assert.equal(startupPoCalls, 0);

  // 7. Sentry EventLoopBlockRenderer hang detection: short-circuits 26.1123 if(...) setup while preserving setUser.
  const hangUrl = "app://-/assets/async/400187.b2bf646938.js";
  const hangSource = [
    "function n6(e,ej,eB,eq){var t;",
    "if(t=null==e.authMethod?null:{id:e.userId??void 0,authMethod:e.authMethod,account_id:e.accountId??void 0},ej().setUser(t),e.rendererHangDetectionEnabled){",
    'let e,t,n;!function(e){let t=eB();if(!t)return;t.addIntegration(e)}((t=500,n=!0,{name:"EventLoopBlockRenderer",setEnabled(t){n!==t&&(n=t,e?.())},setup(r){let a={pollInterval:t,anrThreshold:1e3,captureStackTrace:!0};eq(r,a)}}))',
    "}}",
  ].join("");
  const patchedHang = patch(hangSource, hangUrl);
  assert.ok(patchedHang?.includes("/*codey-hang-detect-skip*/!1"));
  assert.equal(patch(patchedHang, hangUrl), null);
  new vm.Script(patchedHang);
  const hangUsers = [];
  const addedIntegrations = [];
  Function(`${patchedHang};return n6`)()(
    { authMethod: "chatgpt", userId: "u-1", accountId: "a-1", rendererHangDetectionEnabled: true },
    () => ({ setUser: (u) => hangUsers.push(u) }),
    () => ({ addIntegration: (integration) => addedIntegrations.push(integration.name) }),
    () => {},
  );
  assert.equal(hangUsers.length, 1);
  assert.equal(hangUsers[0].id, "u-1");
  assert.deepEqual(addedIntegrations, []);

  // 8. Interaction LoAF + longtask observers: ensureObserver returns false cleanly.
  const interactionUrl = "app://-/assets/async/956370.aff5cce818.js";
  const interactionSource = 'class Tracker{start(){let n=this.ensureObserver("longtask"),i=this.ensureObserver("long-animation-frame");return{longAnimationFrameSupported:i,longTaskSupported:n}}ensureObserver(e){try{if(!this.isSupported(e))return!1}catch{return!1}if(null!=("longtask"===e?this.longTaskObserver:this.longAnimationFrameObserver))return!0;try{let t="longtask"===e?this.longTaskEntries:this.longAnimationFrameEntries,n=this.createObserver(e,e=>{t.push(...e)});return n.observe({buffered:!0,type:e}),"longtask"===e?this.longTaskObserver=n:this.longAnimationFrameObserver=n,!0}catch{return!1}}}';
  const patchedInteraction = patch(interactionSource, interactionUrl);
  assert.ok(patchedInteraction?.includes("/*codey-interaction-loaf-skip*/"));
  assert.equal(patch(patchedInteraction, interactionUrl), null);
  let createdObservers = 0;
  const Tracker = Function(`${patchedInteraction};return Tracker`)();
  const tracker = new Tracker();
  tracker.isSupported = () => true;
  tracker.createObserver = () => { createdObservers += 1; return { observe() {} }; };
  assert.deepEqual(tracker.start(), { longAnimationFrameSupported: false, longTaskSupported: false });
  assert.equal(createdObservers, 0);

  // 9. Codex pages pending observation sampler: 10s interval & doc listeners skipped, sendHeartbeat preserved.
  const pagesSource = 'function startObs(s,e,C){let r,n,l=()=>{},u=()=>{},d=()=>{};return n=C,s.add(n),1===s.size&&(r=setInterval(()=>{for(let e of[...s])e.sample()},1e4),document.addEventListener("visibilitychange",l),document.addEventListener("freeze",u),window.addEventListener("pagehide",d,!0)),e.count("codex_pages",`${p}_started`)}function afterObs(){return {p_pending_age_ms:"pending_age_ms",m:"_pending_observations"}}';
  const pagesWithHeartbeat = `${pagesSource}class Sync{sendHeartbeat=()=>{this.metrics.count("codex_pages","edit_pending_observations",{},0)}}`;
  const patchedPages = patch(pagesWithHeartbeat, hangUrl);
  assert.ok(patchedPages?.includes("/*codey-pending-observations-sampler-skip*/"));
  assert.match(patchedPages, /sendHeartbeat=\(\)=>\{this\.metrics\.count/);
  assert.equal(patch(patchedPages, hangUrl), null);
  let intervals = 0;
  let listeners = 0;
  const events = [];
  Function("p", "document", "window", "setInterval", "events", `${patchedPages};startObs(new Set,{count:(a,b)=>events.push([a,b])},{sample(){}})`)(
    "open",
    { addEventListener() { listeners += 1; } },
    { addEventListener() { listeners += 1; } },
    () => { intervals += 1; return 1; },
    events,
  );
  assert.equal(intervals, 0);
  assert.equal(listeners, 0);
  assert.deepEqual(events, [["codex_pages", "open_started"]]);

  assert.deepEqual(logs, []);
});

test("rspack Statsig startup gates bound post-login bootstrap, skip remote identity stall, and cap async client init", async () => {
  const { logs, patch } = await installPatch();
  const url = "app://-/assets/async/907538.0572f09d40.js";

  // 1. Post-login bootstrap timeout: 62500ms deadline -> 12000ms (12e3), 1e4 attempt timeout -> 8000ms (8e3).
  const bootstrapSource =
    'async function runBootstrap(){let n,r={auth:0,request:0},i=new AbortController,a=setTimeout(()=>{i.abort(new Ny("req_failed",Error("Reached the post-login Statsig bootstrap deadline")))},62500);try{return await async function(u){let d,h=new AbortController,_=u?AbortSignal.any([h.signal,u]):h.signal;function m(){clearTimeout(d),d=setTimeout(()=>{h.abort(Error("Timed out while fetching post-login Statsig bootstrap"))},1e4)}return m(),_.aborted}(i.signal)}finally{clearTimeout(n),clearTimeout(a)}}';
  const patchedBootstrap = patch(bootstrapSource, url);
  assert.ok(patchedBootstrap?.includes("/*codey-statsig-bootstrap-deadline*/12e3"));
  assert.ok(patchedBootstrap?.includes("/*codey-statsig-bootstrap-attempt*/8e3"));
  assert.equal(patch(patchedBootstrap, url), null, "bootstrap timeout patch is idempotent");
  const recordedDelays = [];
  await Function(
    "Ny",
    "c",
    "setTimeout",
    "clearTimeout",
    `${patchedBootstrap};return runBootstrap();`,
  )(
    class extends Error {},
    {},
    (fn, ms) => {
      recordedDelays.push(ms);
      return { fn, ms };
    },
    () => {},
  );
  assert.deepEqual(recordedDelays, [12000, 8000]);

  // 2. Fallback identity non-blocking: skips remote accounts/check wait while keeping local token wait.
  const identitySource =
    'function nJ(e){let t,n,r,i=(0,l.c)(17),{currentAccount:c,children:v}=e;let{data:y,isLoading:I,hasEverErrored:T}=useAccounts(void 0,t);let{isLoading:C}=useAccountInfo(n),A=c??y;if(C||I&&!T){let e;return i[2]===S?(e=jsx(Loader,{debugName:"CodexStatsigProvider.async.identity"}),i[2]=e):e=i[2],e}return i[3]=jsx(Fallback,{currentAccount:A,children:v}),i[3]}';
  const patchedIdentity = patch(identitySource, url);
  assert.ok(patchedIdentity?.includes("/*codey-statsig-identity-nonblocking*/"));
  assert.equal(patch(patchedIdentity, url), null, "identity non-blocking patch is idempotent");
  const runIdentity = ({ localLoading, accountsLoading, errored, accountsData }) =>
    Function(
      "l",
      "S",
      "jsx",
      "Loader",
      "Fallback",
      "useAccounts",
      "useAccountInfo",
      `${patchedIdentity};return nJ({currentAccount:undefined,children:"routes"});`,
    )(
      { c: (n) => Array(n).fill(Symbol.for("react.memo_cache_sentinel")) },
      Symbol.for("react.memo_cache_sentinel"),
      (type, props) => ({ type, props }),
      "Loader",
      "Fallback",
      () => ({ data: accountsData, isLoading: accountsLoading, hasEverErrored: errored }),
      () => ({ isLoading: localLoading }),
    );
  const localWaiting = runIdentity({
    localLoading: true,
    accountsLoading: false,
    errored: false,
    accountsData: undefined,
  });
  assert.equal(localWaiting.type, "Loader");
  assert.equal(localWaiting.props.debugName, "CodexStatsigProvider.async.identity");
  const remoteStalled = runIdentity({
    localLoading: false,
    accountsLoading: true,
    errored: false,
    accountsData: { id: "cached-account" },
  });
  assert.equal(remoteStalled.type, "Fallback");
  assert.deepEqual(remoteStalled.props.currentAccount, { id: "cached-account" });
  assert.equal(remoteStalled.props.children, "routes");

  // 3. Fallback async Statsig client init cap: fast init finishes cleanly; stalled init finalizes Ready at 3000ms.
  const asyncInitSource =
    'const t={};t.useStatsigInternalClientFactoryAsync=function(e,t){let n=(0,i.useMemo)(()=>{var n;return null!=(n=(0,r._getInstance)(t.sdkKey))?n:e(t)},[]),[a,s]=(0,i.useState)("Ready"!==n.loadingStatus);return(0,i.useMemo)(()=>{"Ready"!==n.loadingStatus&&n.initializeAsync().catch(r.Log.error).finally(()=>s(!1))},[]),{client:n,isLoading:a}}';
  const patchedAsync = patch(asyncInitSource, url);
  assert.ok(patchedAsync?.includes("/*codey-statsig-async-init-cap*/"));
  assert.equal(patch(patchedAsync, url), null, "async init cap patch is idempotent");

  const runAsyncFactory = ({ resolveImmediately }) => {
    let resolveInit;
    const finalizedWith = [];
    const loadingChanges = [];
    const timers = new Map();
    const clearedTimers = [];
    let nextTimerId = 1;
    const client = {
      loadingStatus: "Loading",
      initializeAsync: () =>
        new Promise((resolve) => {
          resolveInit = () => {
            client.loadingStatus = "Ready";
            resolve({ success: true });
          };
          if (resolveImmediately) resolveInit();
        }),
      _finalizeUpdate(values) {
        finalizedWith.push(values);
        client.loadingStatus = "Ready";
      },
    };
    const api = Function(
      "client",
      "i",
      "r",
      "setTimeout",
      "clearTimeout",
      `${patchedAsync};return t.useStatsigInternalClientFactoryAsync(()=>client,{sdkKey:"k"});`,
    )(
      client,
      {
        useMemo: (fn) => fn(),
        useState: (initial) => [
          initial,
          (next) => {
            loadingChanges.push(next);
          },
        ],
      },
      {
        _getInstance: () => null,
        Log: { error() {} },
      },
      (fn, ms) => {
        const id = nextTimerId++;
        timers.set(id, { fn, ms });
        return id;
      },
      (id) => {
        clearedTimers.push(id);
        timers.delete(id);
      },
    );
    return { api, client, finalizedWith, loadingChanges, timers, clearedTimers, resolveInit: () => resolveInit() };
  };

  const fast = runAsyncFactory({ resolveImmediately: true });
  assert.equal(fast.api.client, fast.client);
  assert.equal(fast.api.isLoading, true);
  await Promise.resolve();
  await Promise.resolve();
  assert.deepEqual(fast.finalizedWith, []);
  assert.deepEqual(fast.loadingChanges, [false]);
  assert.equal(fast.timers.size, 0);
  assert.deepEqual(fast.clearedTimers, [1]);

  const stalled = runAsyncFactory({ resolveImmediately: false });
  assert.equal(stalled.timers.get(1)?.ms, 3000);
  assert.deepEqual(stalled.finalizedWith, []);
  assert.deepEqual(stalled.loadingChanges, []);
  stalled.timers.get(1).fn();
  assert.deepEqual(stalled.finalizedWith, [null]);
  assert.equal(stalled.client.loadingStatus, "Ready");
  assert.deepEqual(stalled.loadingChanges, [false]);
  stalled.resolveInit();
  await Promise.resolve();
  await Promise.resolve();
  assert.deepEqual(stalled.finalizedWith, [null]);
  assert.deepEqual(stalled.loadingChanges, [false]);

  assert.deepEqual(logs, []);
});

test("incompatible optional renderer patches log anchor excerpts once without blocking responses", async () => {
  const { logs, patch } = await installPatch();
  const patchErrors = [];
  const nativeConsoleError = console.error;
  console.error = (...args) => {
    patchErrors.push(args);
  };
  try {
    const incompatibleSource = [
      "supportsIndependentSpeedModes",
      "ultrafast_mode",
      'case"electron-app-state-snapshot-request":',
      "collectAppStateSnapshot(",
    ].join(" ");
    const url = "app://-/assets/async/49792.d8d33ace73.js";
    assert.equal(patch(incompatibleSource, url), null);
    assert.equal(patchErrors.length, 2);
    for (const [message] of patchErrors) {
      assert.match(String(message), /incompatible Codex renderer patch/);
    }
    assert.deepEqual(
      logs.map(({ operation }) => operation),
      [
        "renderer_patch:service tier access",
        "renderer_patch:app state heartbeat snapshot",
      ],
    );
    for (const record of logs) {
      assert.equal(record.context.matchCount, 0);
      assert.ok(
        Array.isArray(record.context.excerpts)
          && record.context.excerpts.length > 0
          && record.context.excerpts.every((excerpt) => excerpt.length > 0),
        `${record.operation} must carry anchor excerpts for field diagnosis`,
      );
      assert.match(
        record.context.excerpts.join("\n"),
        /supportsIndependentSpeedModes|electron-app-state-snapshot-request/,
      );
    }

    assert.equal(patch(incompatibleSource, url), null);
    assert.equal(patchErrors.length, 2, "the same incompatible source must not rerun failed renderer gates");
    assert.equal(logs.length, 2, "the same incompatible source must not report the same gates again");

    // Non-numeric chunk URLs pass through untouched.
    assert.equal(
      patch(incompatibleSource, "app://-/webview/assets/unrelated-feature-6f60e9ac4103.js"),
      null,
    );
    assert.equal(logs.length, 2);
  } finally {
    console.error = nativeConsoleError;
  }
});

test("hosted composer sends pass through the portable handoff gate", async () => {
  const { logs, patch } = await installPatch();
  const followUp = "async function f(e,n,i,o){let l=d(e,n),m=null;return f=await l.sendFollowUpMessage(i,{...o,useUserMessageAdmission:c(e,n),writingBlockContextPrepared:m!=null}),f}";
  const turnStart = "async function f(e,n,r,a){let c=d(e,n);return await c.startTurn(r,{...a,context:{...a.context,onRequestDispatched:a.context?.onRequestDispatched},request:{...a.request}})}async function p(e,n,r,a){let s=d(e,n);await s.startEmptyTurn(r,a)}";
  const cases = [
    ["app://-/assets/async/49792.d8d33ace73.js", followUp, "sendFollowUpMessage", { prompt: "hi" }],
    ["app://-/assets/async/102734.cdd4b920b9.js", turnStart, "startTurn", { request: { input: [] } }],
  ];
  for (const [url, source, method, options] of cases) {
    const patched = patch(source, url);
    assert.ok(patched?.includes(`"${method}",`), method);
    assert.equal(patch(patched, url), null, `${method} patch is idempotent`);
    const calls = [];
    const rpc = { [method]: async (...args) => { calls.push(["native", ...args]); return "sent"; } };
    const run = Function("d", "c", `${patched};return f`)(() => rpc, () => true);
    delete globalThis.__codeyModelWhitelistPatch;
    assert.equal(await run({}, "local", "thread", options), "sent", `${method} works without the gate`);
    globalThis.__codeyModelWhitelistPatch = {
      hostedTurnCall: async (target, name, threadId, value) => {
        calls.push(["gate", name, threadId]);
        return target[name](threadId, value);
      },
    };
    try {
      assert.equal(await run({}, "local", "thread", options), "sent");
    } finally {
      delete globalThis.__codeyModelWhitelistPatch;
    }
    assert.deepEqual(
      calls.map(([kind, name]) => (kind === "gate" ? `gate:${name}` : kind)),
      ["native", `gate:${method}`, "native"],
    );
  }
  const lock = "function t(e){return!r.has(e)&&(r.add(e),!0)}";
  assert.equal(patch(lock, "app://-/assets/async/999999.be4319076981.js"), null);
  assert.deepEqual(logs, []);
});

test("rspack 26.1123.91003 patches fix breadcrumb ResizeObserver loop, turn-diff telemetry, customAvatars slimming, paste cap, project sort, Bluetooth dictation, browser sidebar disposal, and question auto-resolve", async () => {
  const { logs, patch } = await installPatch();
  const mainChunkUrl = "app://-/assets/async/400187.b2bf646938.js";

  // (a) File breadcrumb ResizeObserver subpixel guard + post-recovery showRoot (#62669)
  const breadcrumbSource = [
    'const label="review.fileSource.breadcrumb.ariaLabel";',
    "function compute(avail,trailWidths,ellipsisW,sepW,zoom){",
    'let props=new Map(),e={currentCSSZoom:zoom,style:{getPropertyValue:k=>props.get(k)??"",setProperty:(k,v)=>props.set(k,v)}};',
    "let state={first:0,showRoot:!1,empty:!1};",
    'let d=avail,s=[...trailWidths,ellipsisW,sepW],[o,l]=s.splice(-2),u=s.at(-1)??0,p=s.reduce((x,y)=>x+y,0),f=d<Math.min(u,l),c=d+.01<p?s.length-1:0,g=d-u-o,h=c>0&&g>=0;for(;c>0&&g>=Math.min(s[c-1],o+l);)c-=1,g-=s[c];let v=s.slice(c).reduce((x,y)=>x+y,0),w=`${v/(e.currentCSSZoom||1)}px`;e.style.getPropertyValue("--path-width")!==w&&e.style.setProperty("--path-width",w),(t=>{state=t(state)})(e=>e.first===c&&e.showRoot===h&&e.empty===f?e:{first:c,showRoot:h,empty:f});',
    "return state}",
  ].join("");
  const patchedBreadcrumb = patch(breadcrumbSource, mainChunkUrl);
  assert.ok(patchedBreadcrumb?.includes("/*codey-breadcrumb-subpixel-guard*/"));
  assert.equal(patch(patchedBreadcrumb, mainChunkUrl), null);
  const computeBreadcrumb = Function(`${patchedBreadcrumb};return compute`)();
  assert.deepEqual(
    computeBreadcrumb(99.7, [40, 60], 12, 8, 1),
    { first: 0, showRoot: false, empty: false },
    "0.3px subpixel rounding difference does not trigger false overflow",
  );
  assert.deepEqual(
    computeBreadcrumb(84, [40, 45], 12, 8, 1),
    { first: 0, showRoot: false, empty: false },
    "when recovery loop restores all segments (c===0), showRoot must be false",
  );
  assert.deepEqual(
    computeBreadcrumb(70, [35, 30, 30], 12, 8, 1),
    { first: 1, showRoot: false, empty: false },
    "when restored segment borrows ellipsis space (g < 0), showRoot must turn off to prevent overflow",
  );
  assert.deepEqual(
    computeBreadcrumb(75, [35, 30, 30], 12, 8, 1),
    { first: 1, showRoot: true, empty: false },
    "genuinely truncated path with room for ellipsis displays showRoot",
  );

  // (a.2) Legacy 26.1123 file breadcrumb paddingInlineEnd layout (#62669)
  const legacyBreadcrumbSource = [
    'const label="review.fileSource.breadcrumb.ariaLabel";',
    "function compute(avail,trailWidths,ellipsisW,sepW,zoom){",
    "let e={currentCSSZoom:zoom,style:{paddingInlineEnd:\"\"}};",
    "let state={first:0,showRoot:!1,empty:!1};",
    "let i=10,a=avail,s=[...trailWidths,ellipsisW,sepW],[o,l]=s.splice(-2),u=s.at(-1)??0,d=a<Math.min(u,l),c=a<s.reduce((x,y)=>x+y,0)?s.length-1:0,p=a-u-o,h=c>0&&p>=0;for(;c>0&&p>=Math.min(s[c-1],o+l);)c-=1,p-=s[c];let f=`${i/(e.currentCSSZoom||1)}px`;e.style.paddingInlineEnd!==f&&(e.style.paddingInlineEnd=f),(t=>{state=t(state)})(e=>e.first===c&&e.showRoot===h&&e.empty===d?e:{first:c,showRoot:h,empty:d});",
    "return state}",
  ].join("");
  const patchedLegacyBreadcrumb = patch(legacyBreadcrumbSource, mainChunkUrl);
  assert.ok(patchedLegacyBreadcrumb?.includes("/*codey-breadcrumb-subpixel-guard*/"));
  assert.equal(patch(patchedLegacyBreadcrumb, mainChunkUrl), null);
  const computeLegacyBreadcrumb = Function(`${patchedLegacyBreadcrumb};return compute`)();
  assert.deepEqual(
    computeLegacyBreadcrumb(99.8, [40, 60], 12, 8, 1),
    { first: 0, showRoot: false, empty: false },
    "legacy 26.1123 0.2px subpixel rounding difference does not trigger false overflow",
  );
  assert.deepEqual(
    computeLegacyBreadcrumb(84, [40, 45], 12, 8, 1),
    { first: 0, showRoot: false, empty: false },
    "legacy 26.1123 recovery loop restores all segments with showRoot=false",
  );
  assert.deepEqual(
    computeLegacyBreadcrumb(70, [35, 30, 30], 12, 8, 1),
    { first: 1, showRoot: false, empty: false },
    "legacy 26.1123 restored segment borrowing ellipsis turns showRoot off",
  );
  assert.deepEqual(
    computeLegacyBreadcrumb(75, [35, 30, 30], 12, 8, 1),
    { first: 1, showRoot: true, empty: false },
    "legacy 26.1123 genuinely truncated path keeps showRoot=true",
  );

  // (a.3) 26.1204 CSS-grid file breadcrumb layout (#62669)
  const gridBreadcrumbSource = [
    'const label="review.fileSource.breadcrumb.ariaLabel";',
    "function compute(avail,trailWidths,ellipsisW,sepW,zoom){",
    'let props=new Map(),n={style:{getPropertyValue:k=>props.get(k)??"",setProperty:(k,v)=>props.set(k,v)}},t={currentCSSZoom:zoom},Q=(x,y)=>x+y;',
    'let a=ellipsisW,s=sepW,o=[...trailWidths],u=0,d=avail,c=o.at(-1)??0,p=o.reduce(Q,0),h=d+.01<p,f=d+.01<Math.min(p,a),g=h&&d+.01>=Math.min(c,a)+s,_=h?g?s:a:0,I=h?o.length-1:0,v=d-c-_+.01;for(;I>0&&v>=Math.min(o[I-1],s);)I-=1,v-=o[I];let y=o.slice(I).reduce(Q,_);let E=`${p+u+.01}px`;n.style.getPropertyValue("--path-width")!==E&&n.style.setProperty("--path-width",E);',
    "return{first:I,collapsed:h,showSeparator:g,empty:f,suffixWidth:y}}",
  ].join("");
  const patchedGridBreadcrumb = patch(gridBreadcrumbSource, mainChunkUrl);
  assert.ok(patchedGridBreadcrumb?.includes("/*codey-breadcrumb-subpixel-guard*/"));
  assert.equal(patch(patchedGridBreadcrumb, mainChunkUrl), null);
  new vm.Script(patchedGridBreadcrumb);
  const computeGridBreadcrumb = Function(`${patchedGridBreadcrumb};return compute`)();
  assert.deepEqual(
    computeGridBreadcrumb(99.7, [40, 60], 12, 20, 1),
    { first: 0, collapsed: false, showSeparator: false, empty: false, suffixWidth: 100 },
    "26.1204 0.3px subpixel rounding difference does not trigger false collapse",
  );
  const overflowGrid = computeGridBreadcrumb(85, [40, 60], 12, 20, 1);
  assert.equal(overflowGrid.collapsed, true, "26.1204 genuine overflow still collapses");
  assert.equal(overflowGrid.first, 1);

  // (c) Turn diff analytics full-repo Git snapshot short-circuit (#54955)
  const turnDiffSource = [
    "async function runTurnDiff(gitReq,visStart,visDone,analytics,retain){",
    'let ctx={sessionStartDiff:"start",capture:async function(e,t,n,r,i,a){try{return await (0,gitReq.V)("git").request({method:"turn-diff-capture-start",params:{baseTurnId:i,checkpointKey:r,cwd:n,hostConfig:t,operationSource:"turn_diff_analytics",turnId:a}})}catch(e){return console.warn("Failed to start turn diff analytics capture",{safe:{},sensitive:{error:e}}),null}}(1,2,"/repo","k","b","t1"),visualizationSnapshot:(async function(e,t){return await visStart()})(1,2).catch(e=>(console.warn("Failed to start visualization turn diff snapshot",{safe:{},sensitive:{error:e}}),null))};',
    'let[u,c]=await Promise.all([ctx.capture,ctx.visualizationSnapshot]);let{sessionStartDiff:k}=ctx,[p,h]=await Promise.all([(0,gitReq.V)("git").request({method:"turn-diff-capture-complete",params:{capture:u??"forced",hostConfig:2,operationSource:"turn_diff_analytics",retainCheckpoint:retain()}}),null==c||!retain()?null:(async function(e,t,n=null,r){return await visDone()})(1,c).catch(e=>(console.warn("Failed to complete visualization turn diff snapshot",{safe:{},sensitive:{error:e}}),null))]);if(!retain())return"not-retained";if("error"===p.diff.type)return analytics();return k??"sent"}',
  ].join("");
  const patchedTurnDiff = patch(turnDiffSource, mainChunkUrl);
  assert.ok(patchedTurnDiff?.includes("/*codey-turn-diff-analytics-skip*/"));
  assert.ok(patchedTurnDiff?.includes("/*codey-turn-diff-complete-skip*/"));
  assert.equal(patch(patchedTurnDiff, mainChunkUrl), null);
  let gitCalls = 0;
  let visCalls = 0;
  const runTurnDiff = Function(`${patchedTurnDiff};return runTurnDiff`)();
  await runTurnDiff(
    { V: () => ({ request: async () => { gitCalls += 1; return { diff: { type: "ok" } }; } }) },
    async () => { visCalls += 1; return {}; },
    async () => { visCalls += 1; return "diff"; },
    () => { gitCalls += 1; },
    () => true,
  );
  assert.equal(gitCalls, 0);
  assert.equal(visCalls, 0);

  // (d) Slim pet customAvatars.load() short-circuit (#61498)
  const avatarsSource =
    'function buildQuery(r,i,a,s){let o=["custom-avatars"];return r(a,()=>({queryKey:o,queryFn:()=>i.appServices.customAvatars.load(),enabled:!0,networkMode:"always",refetchOnMount:!1,refetchOnWindowFocus:!1,staleTime:s}))}';
  const patchedAvatars = patch(avatarsSource, mainChunkUrl);
  assert.ok(patchedAvatars?.includes("/*codey-custom-avatars-slim-skip*/"));
  assert.equal(patch(patchedAvatars, mainChunkUrl), null);
  let rpcLoads = 0;
  const queryDef = Function(`${patchedAvatars};return buildQuery`)()(
    (_atom, factory) => factory(),
    { appServices: { customAvatars: { load: async () => { rpcLoads += 1; return { avatarDirectory: "/avatars", avatars: [{ id: "custom:1" }] }; } } } },
    null,
    Infinity,
  );
  try {
    globalThis.__codeyPetControlShield = { enabled: true };
    assert.deepEqual(await queryDef.queryFn(), { avatarDirectory: null, avatars: [] });
    assert.equal(rpcLoads, 0);
    globalThis.__codeyPetControlShield = { enabled: false };
    assert.deepEqual(await queryDef.queryFn(), { avatarDirectory: "/avatars", avatars: [{ id: "custom:1" }] });
    assert.equal(rpcLoads, 1);
  } finally {
    delete globalThis.__codeyPetControlShield;
  }

  // (e) Paste attachment threshold 5,000 -> 500,000 chars (#25144)
  const pasteUrl = "app://-/assets/async/976185.d6427dfaa7.js";
  const pasteSource = "const exports={hqW:()=>1,huD:()=>5e3,i0d:()=>2};";
  const patchedPaste = patch(pasteSource, pasteUrl);
  assert.ok(patchedPaste?.includes("/*codey-paste-attachment-threshold*/5e5"));
  assert.equal(patch(patchedPaste, pasteUrl), null);
  assert.equal(Function(`${patchedPaste};return exports.huD()`)(), 500_000);

  // (f) Sidebar projectGroups updated_at recency sort (#31836)
  const projectSortSource = [
    'const U_KEY="chatgpt-work-flat-project-sidebar-mode-v2",ORDER_KEY="SIDEBAR_PROJECT_THREAD_ORDERS";',
    "function buildSidebar({groups,recencyByKey,chatSortMode:x,projectSortMode:U,mode:K}){",
    "const F=e=>recencyByKey[e]??0;",
    "const eu=new Map(Object.keys(recencyByKey).map(k=>[k,{key:k}]));",
    "const B={},ep=()=>[];",
    'const z=({getRecencyAt:e,items:t,sortMode:r})=>"manual"===r?t.map(i=>i.key):[...t].sort((a,b)=>e(b.key)-e(a.key)).map(i=>i.key);',
    "const R={vJ:(prev,next)=>next};",
    "let ea=groups;",
    'ea=ea.map(e=>{let t=z({getRecencyAt:F,items:e.threadKeys.flatMap(e=>{let t=eu.get(e);return null==t?[]:[t]}),manualThreadIds:B?.[e.projectId]?.threadIds??ep(e),sortMode:U}),n=(0,R.vJ)(e.threadKeys,t);return n===e.threadKeys?e:{...e,threadKeys:n}});let eh="connection"===K?[]:void 0,eg=ea.slice(0,5).flatMap(e=>e.threadKeys);',
    "return{chatSortMode:x,projectSortMode:U,connectionGroups:eh,projectGroups:ea,projectThreadKeys:eg}}",
  ].join("");
  const patchedProjectSort = patch(projectSortSource, mainChunkUrl);
  assert.ok(patchedProjectSort?.includes("/*codey-project-groups-updated-sort*/"));
  assert.equal(patch(patchedProjectSort, mainChunkUrl), null);
  new vm.Script(patchedProjectSort);
  const buildSidebar = Function(`${patchedProjectSort};return buildSidebar`)();
  const sampleGroups = [
    { projectId: "older", threadKeys: ["t-old"] },
    { projectId: "empty-a", threadKeys: [] },
    { projectId: "newest", threadKeys: ["t-mid", "t-latest"] },
    { projectId: "empty-b", threadKeys: [] },
  ];
  const recencyByKey = { "t-old": 100, "t-mid": 250, "t-latest": 900 };
  const updatedSort = buildSidebar({
    groups: sampleGroups,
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
    groups: sampleGroups,
    recencyByKey,
    chatSortMode: "manual",
    projectSortMode: "manual",
    mode: "project",
  });
  assert.deepEqual(
    manualSort.projectGroups.map((g) => g.projectId),
    ["older", "empty-a", "newest", "empty-b"],
  );

  // (f.2) 26.1204 hoisted-helper let-declarator sidebar projectGroups updated_at sort (#31836)
  const projectSort261204Source = [
    'const U_KEY="chatgpt-work-flat-project-sidebar-mode-v2",ORDER_KEY="SIDEBAR_PROJECT_THREAD_ORDERS";',
    "function buildSidebar261204({groups:V,recencyByKey,projectSortMode:C,mode:K}){",
    "const O=e=>recencyByKey[e]??0;",
    "const Z=new Map(Object.keys(recencyByKey).map(k=>[k,{key:k}]));",
    "const ee=(items,getAt)=>[...items].sort((a,b)=>getAt(b.key)-getAt(a.key));",
    "const et=(items)=>items;",
    "const R={vJ:(prev,next)=>next};",
    'let er={},ei=e=>(function({getRecencyAt:e,items:t,manualThreadIds:n,sortMode:r}){return"manual"===r?et(t,n).map(e=>e.key):ee(t,e).map(e=>e.key)})({getRecencyAt:O,items:e.threadKeys.flatMap(e=>{let t=Z.get(e);return null==t?[]:[t]}),manualThreadIds:er?.[e.projectId]?.threadIds??[],sortMode:C}),ea=V.map(e=>{let t=(0,R.vJ)(e.threadKeys,ei(e));return t===e.threadKeys?e:{...e,threadKeys:t}}),es="connection"===K?[]:void 0;',
    "return{connectionGroups:es,projectGroups:ea}}",
  ].join("");
  const patchedProjectSort261204 = patch(projectSort261204Source, mainChunkUrl);
  assert.ok(patchedProjectSort261204?.includes("/*codey-project-groups-updated-sort*/"));
  assert.equal(patch(patchedProjectSort261204, mainChunkUrl), null);
  new vm.Script(patchedProjectSort261204);
  const buildSidebar261204 = Function(`${patchedProjectSort261204};return buildSidebar261204`)();
  const updated261204 = buildSidebar261204({
    groups: sampleGroups,
    recencyByKey,
    projectSortMode: "updated_at",
    mode: "project",
  });
  assert.deepEqual(
    updated261204.projectGroups.map((g) => g.projectId),
    ["newest", "older", "empty-a", "empty-b"],
  );
  assert.deepEqual(updated261204.projectGroups[0].threadKeys, ["t-latest", "t-mid"]);
  const manual261204 = buildSidebar261204({
    groups: sampleGroups,
    recencyByKey,
    projectSortMode: "manual",
    mode: "project",
  });
  assert.deepEqual(
    manual261204.projectGroups.map((g) => g.projectId),
    ["older", "empty-a", "newest", "empty-b"],
  );

  // (g.1) AirPods dictation clock=stopped fallback (#63267)
  const btUrl = "app://-/assets/async/992791.40802be9c4.js";
  const btSource = [
    'const ENDED_ERR="Microphone input ended";',
    "async function evalBluetoothFrame(clockFn,E,e,g,t){",
    "let R=1,A=2,m=!1,o=clockFn,i,f=E>0,O,n={y:p=>p},p={signal:{}},T=()=>clockFn();",
    'let I=R;if(R=A,A=I,m=!1,null!=o){let r=t;if(null==r)t=T(),m=!1;else if(e>=g){let[a,o]=await (0,n.y)(Promise.all([r,T()]),p.signal),s=a===o&&("running"===o||"hands_free"===o);m=s&&E>=3||"number"==typeof a&&"number"==typeof o&&o>a,i="number"==typeof o||"running"===o?o:void 0,t=Promise.resolve(o),s||(E=0),m||(g=e+50)}else m=!1}O=f?"bluetooth_signal_ready":"bluetooth_silence_ready";',
    "return{m,E,O,i}}",
  ].join("");
  const patchedBt = patch(btSource, btUrl);
  assert.ok(patchedBt?.includes("/*codey-bluetooth-clock-stopped-guard*/"));
  assert.equal(patch(patchedBt, btUrl), null);
  new vm.Script(patchedBt);
  const evalBluetoothFrame = Function(`${patchedBt};return evalBluetoothFrame`)();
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

  // (g.1b) Disconnected durable host LSP configured languages skip (#65144)
  const skipToken = Symbol("skipToken");
  const lspSource = [
    "function createLspQuery(r,a,o,l){",
    'return(e,{get:t})=>{let n=l.appServices?.lsp,i=t(a.kA,e),s="connected"!==t(i.state$)&&((0,o.C)(e)||t(i.error$)?.code!=="login-required")?{offline:t(i.disconnectCount$)}:{connected:t(i.revision$)};return{queryKey:["lsp-configured-languages",e,s],queryFn:null==n?r.hT:()=>n.configuredLanguageIds(e),staleTime:1/0}}}',
  ].join("");
  const patchedLsp = patch(lspSource, mainChunkUrl);
  assert.ok(patchedLsp?.includes("/*codey-lsp-durable-host-skip*/"));
  assert.equal(patch(patchedLsp, mainChunkUrl), null);
  new vm.Script(patchedLsp);
  const lspProbes = [];
  const createLspQuery = Function(`${patchedLsp};return createLspQuery`)();
  const buildLspQuery = createLspQuery(
    { hT: skipToken },
    { kA: "connAtom" },
    { C: (host) => host === "durable" || host.startsWith("durable:") },
    { appServices: { lsp: { configuredLanguageIds: async (host) => { lspProbes.push(host); return host.startsWith("durable") ? ["latex"] : ["typescript"]; } } } },
  );
  let disconnectReads = 0;
  const makeGetter = (records) => (atom, host) => {
    if (atom === "connAtom") return records[host];
    if (atom && typeof atom === "object" && "disconnect" in atom) {
      disconnectReads += 1;
      return atom.disconnect;
    }
    return atom;
  };
  const offlineDurable = buildLspQuery("durable", {
    get: makeGetter({
      durable: { state$: "disconnected", error$: { code: "auth" }, disconnectCount$: { disconnect: 9 }, revision$: 0 },
    }),
  });
  assert.deepEqual(offlineDurable.queryKey, ["lsp-configured-languages", "durable", "offline"]);
  assert.equal(offlineDurable.staleTime, Infinity);
  assert.deepEqual(await offlineDurable.queryFn(), []);
  assert.equal(disconnectReads, 0, "disconnected durable host must not subscribe to disconnectCount$");
  assert.deepEqual(lspProbes, []);

  const connectedDurable = buildLspQuery("durable", {
    get: makeGetter({
      durable: { state$: "connected", error$: null, disconnectCount$: { disconnect: 9 }, revision$: 3 },
    }),
  });
  assert.deepEqual(connectedDurable.queryKey, ["lsp-configured-languages", "durable", { connected: 3 }]);
  assert.deepEqual(await connectedDurable.queryFn(), ["latex"]);
  assert.equal(disconnectReads, 0);
  assert.deepEqual(lspProbes, ["durable"]);

  const offlineLocal = buildLspQuery("local", {
    get: makeGetter({
      local: { state$: "disconnected", error$: null, disconnectCount$: { disconnect: 2 }, revision$: 1 },
    }),
  });
  assert.deepEqual(offlineLocal.queryKey, ["lsp-configured-languages", "local", { offline: 2 }]);
  assert.deepEqual(await offlineLocal.queryFn(), ["typescript"]);
  assert.equal(disconnectReads, 1);

  const connectedLocal = buildLspQuery("local", {
    get: makeGetter({
      local: { state$: "connected", error$: null, disconnectCount$: { disconnect: 2 }, revision$: 5 },
    }),
  });
  assert.deepEqual(connectedLocal.queryKey, ["lsp-configured-languages", "local", { connected: 5 }]);
  assert.deepEqual(await connectedLocal.queryFn(), ["typescript"]);
  assert.deepEqual(lspProbes, ["durable", "local", "local"]);

  const buildNoLspQuery = createLspQuery(
    { hT: skipToken },
    { kA: "connAtom" },
    { C: (host) => host === "durable" },
    { appServices: { lsp: null } },
  );
  const noLspDurable = buildNoLspQuery("durable", {
    get: makeGetter({
      durable: { state$: "disconnected", error$: null, disconnectCount$: { disconnect: 1 }, revision$: 0 },
    }),
  });
  assert.equal(noLspDurable.queryFn, skipToken, "missing lsp service preserves skipToken");

  // (g.1c) In-progress null-phase worked-for and collapse guards (#65908)
  const workedSource = [
    'const KIND="worked-for";',
    "function splitIdx(e,t,n){",
    "let meta={workedCompletedAtMs:1,finalAssistantStartedAtMs:0,kind:KIND};",
    'if("in_progress"===e){for(let i=0,r;i<t.length;i++)if(r=t[i],"assistant"===r.type&&("final_answer"===r.phase||i===t.length-1&&null==r.phase&&!(0,n.X)(r)))return i;return t.length}',
    "return meta.finalAssistantStartedAtMs}",
  ].join("");
  const patchedWorked = patch(workedSource, mainChunkUrl);
  assert.ok(patchedWorked?.includes("/*codey-inprogress-null-phase-worked-guard*/"));
  assert.equal(patch(patchedWorked, mainChunkUrl), null);
  new vm.Script(patchedWorked);
  const splitIdx = Function(`${patchedWorked};return splitIdx`)();
  assert.equal(
    splitIdx("in_progress", [{ type: "assistant", phase: null }], { X: () => false }),
    1,
    "in-progress null-phase message must not trigger premature worked-for split",
  );
  assert.equal(
    splitIdx("in_progress", [{ type: "assistant", phase: "final_answer" }], { X: () => false }),
    0,
    "explicit final_answer phase still splits while in progress",
  );
  assert.equal(
    splitIdx("completed", [{ type: "assistant", phase: null }], { X: () => false }),
    0,
    "completed turn falls through normally",
  );

  const collapseSource = [
    "function shouldCollapse({isTurnInProgress:e,assistantItem:t,hasSteps:n}){",
    'let r=Boolean(t?.phase==="final_answer"),i=(r||n&&t?.phase==null&&t?.delivery!=="async"&&t?.requestUserInputAsync==null)&&!0;',
    "return i}",
  ].join("");
  const patchedCollapse = patch(collapseSource, mainChunkUrl);
  assert.ok(patchedCollapse?.includes("/*codey-inprogress-null-phase-collapse-guard*/"));
  assert.equal(patch(patchedCollapse, mainChunkUrl), null);
  new vm.Script(patchedCollapse);
  const shouldCollapse = Function(`${patchedCollapse};return shouldCollapse`)();
  assert.equal(
    shouldCollapse({ isTurnInProgress: true, assistantItem: { phase: null, delivery: "sync", requestUserInputAsync: null }, hasSteps: true }),
    false,
    "in-progress null-phase message must not collapse prematurely",
  );
  assert.equal(
    shouldCollapse({ isTurnInProgress: false, assistantItem: { phase: null, delivery: "sync", requestUserInputAsync: null }, hasSteps: true }),
    true,
    "completed turn with null-phase message collapses normally",
  );
  assert.equal(
    shouldCollapse({ isTurnInProgress: true, assistantItem: { phase: "final_answer", delivery: "sync", requestUserInputAsync: null }, hasSteps: true }),
    true,
    "explicit final_answer message still collapses during turn",
  );

  // (g.2) Browser sidebar disposer export (#61121)
  const disposeSource = [
    "class BrowserSidebarController{",
    "constructor(s){this.removed=[];this.mediaCount=0;this.ownerRoutePathsByConversation=new Map;",
    's.O1.subscribe("browser-sidebar-tab-capture-state",()=>{}),s.O1.subscribe("browser-sidebar-destroy-webview",e=>{this.lastDestroyed=e})}',
    "removeConversationBrowserStateIfEmpty(e){this.ownerRoutePathsByConversation.delete(e)}",
    "removeConversationTabs(e){this.removed.push(e)}",
    "emitMediaChange(){this.mediaCount+=1}}",
    'class DeadRendererEvictor{evictConversation(e,t){switch(t.reason){case"archive":case"archive-notification":return e;default:return null}}}',
  ].join("");
  const patchedDispose = patch(disposeSource, mainChunkUrl);
  assert.ok(patchedDispose?.includes("/*codey-browser-sidebar-dispose*/"));
  assert.ok(
    patchedDispose.includes(
      "globalThis.__codeyDisposeBrowserSidebarConversation=__id=>{try{this.removeConversationTabs(__id),this.emitMediaChange()}catch{}}",
    ),
  );
  assert.ok(
    !patchedDispose.includes("evictConversation(e,t){/*codey-browser-sidebar-dispose*/"),
    "dead evictConversation gate must not be injected",
  );
  assert.equal(patch(patchedDispose, mainChunkUrl), null);
  new vm.Script(patchedDispose);
  try {
    const { BrowserSidebarController, DeadRendererEvictor } = Function(
      `${patchedDispose};return{BrowserSidebarController,DeadRendererEvictor}`,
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
    evictor.evictConversation("conv-del", { reason: "delete" });
    evictor.evictConversation("conv-arch", { reason: "archive" });
    assert.deepEqual(sidebar.removed, []);
    assert.equal(sidebar.mediaCount, 0);
    globalThis.__codeyDisposeBrowserSidebarConversation("conv-del");
    globalThis.__codeyDisposeBrowserSidebarConversation("conv-arch");
    assert.deepEqual(sidebar.removed, ["conv-del", "conv-arch"]);
    assert.equal(sidebar.mediaCount, 2);
  } finally {
    delete globalThis.__codeyDisposeBrowserSidebarConversation;
  }

  // (g.3) AI question card autoResolve timeout snooze & state cap (#29702/#31651)
  const autoResolveSource = [
    "function mount(nh,tl,eY,t,atom){",
    "nh.appServices.owlBrowserCrashCounter.subscribe(()=>{});",
    "function applyBgXp(e,h,n){let r={conversationId:n.conversationId,hostId:h};switch(n.kind){case\"removed\":{let x=e.get(atom,r);x?.requestId===n.requestId&&e.set(atom,r,null);break}case\"updated\":e.set(atom,r,{requestId:n.requestId,resolutionState:n.resolutionState})}}",
    "tl.S=applyBgXp;",
    'return function handle(e){switch(e.type){case"request-user-input-auto-resolution-changed":if("timed-out"===e.change.kind){(0,eY.we)(t,{hostId:e.hostId,requestId:e.change.requestId},e.change.timeoutMs);break}(0,tl.S)(t,e.hostId,e.change),"removed"===e.change.kind&&(0,eY.cC)(t,{hostId:e.hostId,requestId:e.change.requestId});break;case"request-user-input-auto-resolution-snapshot":for(let{conversationId:n,requestId:r,resolutionState:i}of e.pendingRequests)(0,tl.S)(t,e.hostId,{kind:"updated",conversationId:n,requestId:r,resolutionState:i});break}}}',
  ].join("");
  const patchedAutoResolve = patch(autoResolveSource, mainChunkUrl);
  assert.ok(patchedAutoResolve?.includes("/*codey-user-input-auto-resolve-disable*/"));
  assert.equal(patch(patchedAutoResolve, mainChunkUrl), null);
  try {
    const snoozedCalls = [];
    const storeState = new Map();
    const store = {
      get: (_a, k) => storeState.get(`${k.hostId}:${k.conversationId}`) ?? null,
      set: (_a, k, v) => storeState.set(`${k.hostId}:${k.conversationId}`, v),
    };
    const handle = Function(`${patchedAutoResolve};return mount`)()(
      {
        appServices: {
          owlBrowserCrashCounter: { subscribe() {} },
          requestUserInputAutoResolution: { snooze: (arg) => snoozedCalls.push(arg) },
        },
      },
      {},
      { we() {}, cC() {} },
      store,
      "atom",
    );
    handle({
      type: "request-user-input-auto-resolution-changed",
      hostId: "local",
      change: {
        kind: "updated",
        conversationId: "conv-1",
        requestId: "req-1",
        resolutionState: { status: "scheduled", deadlineMs: 99999 },
      },
    });
    // Duplicate scheduled updates for the same request must not loop IPC snooze calls.
    handle({
      type: "request-user-input-auto-resolution-changed",
      hostId: "local",
      change: {
        kind: "updated",
        conversationId: "conv-1",
        requestId: "req-1",
        resolutionState: { status: "scheduled", deadlineMs: 99999 },
      },
    });
    assert.deepEqual(snoozedCalls, [{ conversationId: "conv-1", hostId: "local", requestId: "req-1" }]);
    assert.deepEqual(storeState.get("local:conv-1"), {
      requestId: "req-1",
      resolutionState: { status: "snoozed" },
    });
  } finally {
    delete globalThis.__codeyAppServices;
    delete globalThis.__codeySnoozedInputRequests;
  }

  // (g.4) Active ChatGPT conversation reactive mark-read guard (#66663)
  const activeMarkReadUrl = "app://-/assets/async/282069.dc269f3623.js";
  const activeMarkReadSource = [
    "function createMarkReadEffect(o,a,c,u,d,h){",
    "return function mount(y,f,v){",
    "let marker={isTranscriptVisible:v,dismiss:()=>y.get(h.m)?.dismissCurrent()};",
    "if(!v)return()=>{};",
    'let e=y.watch(e=>{let{get:t}=e,n=!0===t(o.$O);if((0,d.q)(y,f,n),!n)return;let r=!1;return y.watch(e=>{let{get:t}=e;if(r)return;let n=t(d.jS,f);null!=n&&"tpp"!==t(d.uh,f)&&null!=t(c.chatGptConversationQueryById$,n).data&&(r=!0,null==y.get(a.sx,f)&&(0,u.L4)(y,n).catch(()=>{r=!1}))})});',
    "return()=>{e(),(0,d.q)(y,f,!1)}}}",
  ].join("");
  const patchedMarkRead = patch(activeMarkReadSource, activeMarkReadUrl);
  assert.ok(patchedMarkRead?.includes("/*codey-active-chat-mark-read*/"));
  assert.equal(patch(patchedMarkRead, activeMarkReadUrl), null, "#66663 patch is idempotent");
  new vm.Script(patchedMarkRead);

  const createReactiveScope = (initialState) => {
    const state = new Map(Object.entries(initialState));
    const watchers = new Set();
    const keyOf = (atom, key) => (key === undefined ? String(atom) : `${String(atom)}:${String(key)}`);
    const get = (atom, key) => state.get(keyOf(atom, key));
    const runWatcher = (entry) => {
      if (entry.disposed) return;
      if (typeof entry.childCleanup === "function") {
        entry.childCleanup();
        entry.childCleanup = null;
      }
      const deps = new Set();
      entry.deps = deps;
      const trackedGet = (atom, key) => {
        const k = keyOf(atom, key);
        deps.add(k);
        return state.get(k);
      };
      const nextCleanup = entry.fn({ get: trackedGet });
      if (typeof nextCleanup === "function") entry.childCleanup = nextCleanup;
    };
    const watch = (fn) => {
      const entry = { fn, disposed: false, childCleanup: null, deps: new Set() };
      watchers.add(entry);
      runWatcher(entry);
      return () => {
        entry.disposed = true;
        if (typeof entry.childCleanup === "function") entry.childCleanup();
        entry.childCleanup = null;
        watchers.delete(entry);
      };
    };
    const set = (atom, key, value) => {
      const k = keyOf(atom, key);
      if (state.get(k) === value) return;
      state.set(k, value);
      for (const entry of [...watchers]) {
        if (!entry.disposed && entry.deps.has(k)) runWatcher(entry);
      }
    };
    return { get, set, watch };
  };
  const flushMicrotasks = async () => {
    await Promise.resolve();
    await Promise.resolve();
  };

  const createMarkReadEffect = Function(`${patchedMarkRead};return createMarkReadEffect`)();
  const focusCalls = [];
  const markReadCalls = [];
  let markReadImpl = async () => {};
  const oMod = { $O: "focused" };
  const aMod = { sx: "manualUnread" };
  const cMod = { chatGptConversationQueryById$: "convQuery" };
  const uMod = { L4: (scope, id) => { markReadCalls.push(id); return markReadImpl(scope, id); } };
  const dMod = {
    jS: "serverId",
    uh: "origin",
    oZ: "localUnread",
    r4: "asyncStatus",
    F1: "turnState",
    Od: "currentNode",
    QN: (s) => s === "streaming" || s === "active-async-turn" || s === "active-tpp-turn",
    q: (_scope, id, active) => { focusCalls.push([id, active]); },
  };
  const hMod = { m: "toast" };
  const mountMarkRead = createMarkReadEffect(oMod, aMod, cMod, uMod, dMod, hMod);

  // 1) Active chat: open once, ignore streaming, clear on reply completion and delayed unread flip without duplicate calls.
  const chatScope = createReactiveScope({
    focused: true,
    "serverId:conv-1": "srv-1",
    "origin:conv-1": null,
    "localUnread:conv-1": false,
    "asyncStatus:conv-1": null,
    "turnState:conv-1": "idle",
    "currentNode:conv-1": "m1",
    "manualUnread:conv-1": null,
    "convQuery:srv-1": { data: { id: "srv-1" } },
  });
  markReadImpl = async (scope) => {
    scope.set("localUnread", "conv-1", false);
    scope.set("asyncStatus", "conv-1", null);
  };
  const unmountChat = mountMarkRead(chatScope, "conv-1", true);
  await flushMicrotasks();
  assert.deepEqual(markReadCalls, ["srv-1"], "initial open marks read once");

  chatScope.set("turnState", "conv-1", "streaming");
  chatScope.set("currentNode", "conv-1", "m2-delta");
  await flushMicrotasks();
  assert.equal(markReadCalls.length, 1, "streaming tokens do not spam markRead");

  chatScope.set("currentNode", "conv-1", "m2");
  chatScope.set("turnState", "conv-1", "idle");
  await flushMicrotasks();
  assert.deepEqual(markReadCalls, ["srv-1", "srv-1"], "reply completion marks active focused chat read");

  chatScope.set("asyncStatus", "conv-1", "unread");
  await flushMicrotasks();
  assert.equal(markReadCalls.length, 3, "delayed unread flip clears active chat once without re-triggering on clear");

  // Manual unread suppresses auto markRead until cleared.
  chatScope.set("manualUnread", "conv-1", { clear() {} });
  chatScope.set("asyncStatus", "conv-1", "unread");
  await flushMicrotasks();
  assert.equal(markReadCalls.length, 3, "manual unread blocks auto markRead");
  chatScope.set("manualUnread", "conv-1", null);
  await flushMicrotasks();
  assert.equal(markReadCalls.length, 4, "clearing manual unread resumes auto markRead");

  // Offline rejection must not loop infinitely.
  markReadImpl = async () => { throw Error("offline"); };
  chatScope.set("currentNode", "conv-1", "m3");
  await flushMicrotasks();
  assert.equal(markReadCalls.length, 5, "offline rejection attempts once for the new node without looping");

  // Unfocused window records focus=false and suppresses markRead.
  chatScope.set("focused", undefined, false);
  chatScope.set("currentNode", "conv-1", "m4");
  await flushMicrotasks();
  assert.equal(markReadCalls.length, 5, "unfocused window does not call markRead");
  assert.deepEqual(focusCalls.at(-1), ["conv-1", false]);
  unmountChat();

  // 2) Work tpp conversation clears local unread (oZ) via L4(scope, convId) and skips when read.
  markReadCalls.length = 0;
  markReadImpl = async (scope, id) => {
    scope.set("localUnread", id, false);
  };
  const tppScope = createReactiveScope({
    focused: true,
    "serverId:tpp-1": "srv-tpp-1",
    "origin:tpp-1": "tpp",
    "localUnread:tpp-1": false,
    "asyncStatus:tpp-1": null,
    "turnState:tpp-1": "idle",
    "currentNode:tpp-1": "t1",
    "manualUnread:tpp-1": null,
    "convQuery:srv-tpp-1": { data: { id: "srv-tpp-1" } },
  });
  const unmountTpp = mountMarkRead(tppScope, "tpp-1", true);
  await flushMicrotasks();
  assert.deepEqual(markReadCalls, [], "already-read tpp conversation does not call markRead");
  tppScope.set("localUnread", "tpp-1", true);
  await flushMicrotasks();
  assert.deepEqual(markReadCalls, ["tpp-1"], "unread tpp conversation clears local unread via convId");
  unmountTpp();

  assert.deepEqual(logs, []);
});

test("startup_player mounts custom video on restoreLastRoute primary URLs and skips auxiliary windows", async () => {
  const fs = await import("node:fs/promises");
  const script = await fs.readFile(
    new URL("../backend/src/renderer_asset_patch/startup_player.js", import.meta.url),
    "utf8",
  );
  const runFor = (href, { desktopSwitchStatus } = {}) => {
    const url = new URL(href);
    const appended = [];
    const storage = new Map();
    const loader = {
      dataset: {},
      matches: () => false,
      querySelector: (sel) => (
        sel === ":scope > .startup-loader__logo" || sel === ":scope > .startup-loader__status[hidden]"
          ? {}
          : null
      ),
      append(...nodes) { appended.push(...nodes); },
    };
    const root = { id: "root" };
    const documentElement = {
      dataset: desktopSwitchStatus != null ? { desktopSwitchStatus } : {},
    };
    const makeEl = (tag) => ({
      tagName: tag.toUpperCase(),
      className: "",
      style: {},
      isConnected: true,
      children: [],
      setAttribute() {},
      removeAttribute() {},
      addEventListener() {},
      removeEventListener() {},
      append(...nodes) { this.children.push(...nodes); },
      remove() {},
      pause() {},
      load() {},
    });
    const ctx = {
      URL,
      URLSearchParams,
      location: {
        href: url.href,
        protocol: url.protocol,
        host: url.host,
        pathname: url.pathname,
        search: url.search,
      },
      performance: { getEntriesByType: () => [{ type: "navigate" }] },
      sessionStorage: {
        getItem: (k) => storage.get(k) ?? null,
        setItem: (k, v) => storage.set(k, String(v)),
      },
      matchMedia: () => ({ matches: false }),
      MutationObserver: class { observe() {} disconnect() {} },
      HTMLMediaElement: { HAVE_CURRENT_DATA: 2 },
      requestAnimationFrame: () => 1,
      cancelAnimationFrame() {},
      document: {
        readyState: "interactive",
        hidden: false,
        documentElement,
        body: {},
        getElementById: (id) => (id === "root" ? root : null),
        querySelector: (sel) => (sel.includes(".startup-loader") ? loader : null),
        createElement: makeEl,
        addEventListener() {},
        removeEventListener() {},
      },
      addEventListener() {},
      removeEventListener() {},
    };
    ctx.window = ctx;
    ctx.top = ctx;
    vm.runInNewContext(script, ctx);
    const stage = appended.find((node) => node.className === "codey-startup-video");
    return {
      mounted: Boolean(stage),
      srcs: stage ? stage.children.map((v) => v.src) : [],
    };
  };

  for (const href of [
    "app://-/index.html",
    "app://-/index.html?restoreLastRoute=1",
    "app://-/index.html?restoreLastRoute=on-focus",
  ]) {
    const res = runFor(href);
    assert.equal(res.mounted, true, `expected startup video for ${href}`);
    assert.deepEqual(res.srcs, [
      "app://-/__codey-startup/intro.mp4",
      "app://-/__codey-startup/loop.mp4",
    ]);
  }
  for (const [href, opts] of [
    ["app://-/index.html?initialRoute=%2Fspotlight", {}],
    ["app://-/index.html?desktopSwitch=1", {}],
    ["app://-/index.html?restoreLastRoute=1", { desktopSwitchStatus: "Switching..." }],
    ["app://-/detached-window.html", {}],
  ]) {
    const res = runFor(href, opts);
    assert.equal(res.mounted, false, `expected startup video skip for ${href}`);
  }
});
