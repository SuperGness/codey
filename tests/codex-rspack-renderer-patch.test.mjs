import assert from "node:assert/strict";
import test from "node:test";
import vm from "node:vm";

import { loadStartupPatchTemplate } from "./helpers/startup-patch.mjs";

// Fixtures follow the installed desktop's rspack chunks and exercise the rewritten code.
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
  delete globalThis.__codeySecurityWarningShield;
});

test("rspack hosted manager marker registers/cleans up RPC clients and follows reversed null checks", async () => {
  const { logs, patch } = await installPatch();
  const hosted = [
    'function E(e,r){',
    'let O=v.appServices.appServerManagers;if(null==O)throw Error("Desktop host did not provide its AppServerManager service");',
    'let N=(t,n,r)=>{let i=n.connection;n.connection=null,e.set(t,{status:r,client:null}),i?.stop()};',
    'let connect=(t,n,r)=>{let account={hostId:t,rpc:O.account},a={directPortGeneration:r,supportsTranscriptToolUpdates:!0,supportsRemoteFirstSendAdmission:!0};let W={hostId:t,rpc:n,cloudThreadDeletion:O.cloudThreadDeletion,...a,asyncSnapshots:null!=r};return W};',
    'return{dup:()=>O.dup(),connect,disconnect:N}}',
  ].join("");
  const hostedPatched = patch(hosted);
  assert.ok(hostedPatched?.includes("globalThis.__codeyAppServerManagerHosted=true;"));
  assert.ok(hostedPatched?.includes("__codeyAppServerRequestClients"));
  assert.equal(patch(hostedPatched), null, "hosted manager patch is idempotent");
  delete globalThis.__codeyAppServerManagerHosted;
  delete globalThis.__codeyAppServerRequestClients;
  try {
    const init = Function("v", `${hostedPatched};return E`);
    assert.throws(() => init({ appServices: {} })(new Map()), /did not provide/);
    assert.equal(globalThis.__codeyAppServerManagerHosted, undefined);
    const mgr = init({ appServices: { appServerManagers: { dup: () => "dup" } } })(new Map());
    assert.equal(mgr.dup(), "dup");
    assert.equal(globalThis.__codeyAppServerManagerHosted, true);
    mgr.disconnect("local", { connection: null }, "replaced");
    assert.equal(globalThis.__codeyAppServerRequestClients, undefined);
    const rpc = { sendRequest: () => Promise.resolve({}) };
    const connected = mgr.connect("local", rpc, 1);
    assert.equal(connected.supportsTranscriptToolUpdates, true);
    assert.equal(connected.directPortGeneration, 1);
    assert.equal(connected.supportsRemoteFirstSendAdmission, true);
    assert.equal(connected.asyncSnapshots, true);
    const remote = { sendRequest() {} };
    mgr.connect("remote", remote, 2);
    assert.equal(globalThis.__codeyAppServerRequestClients?.get("remote"), remote);
    assert.equal(globalThis.__codeyAppServerRequestClients?.get("local"), rpc);
    mgr.disconnect("local", { connection: { client: {}, stop() {} } }, "replaced");
    assert.equal(globalThis.__codeyAppServerRequestClients?.get("local"), rpc);
    const state = { connection: { client: rpc, stop() {} } };
    mgr.disconnect("local", state, "disconnected");
    assert.equal(globalThis.__codeyAppServerRequestClients?.has("local"), false);
    assert.equal(globalThis.__codeyAppServerRequestClients?.get("remote"), remote);
  } finally {
    delete globalThis.__codeyAppServerManagerHosted;
    delete globalThis.__codeyAppServerRequestClients;
  }
  assert.deepEqual(logs, []);
});

// The desktop ships the access predicate, resolver and menu in separate chunks.
const tierAccess = [
  'const k="default-service-tier";let o="default";',
  'function i(e){let t=e.requirements?.featureRequirements,r=t?.fast_mode!==!1;',
  'return{fast:r,ultrafast:e.supportsIndependentSpeedModes?t?.ultrafast_mode!==!1:r&&t?.ultrafast_mode!==!1}}',
  'function s(e,t){if(null==e||e===o)return!0;if(null==t)return!1;let n=l(e);return"flex"===e||t[n??"fast"]}',
  'function l(e,t){return e==="priority"||e==="fast"||t==="Fast"?"fast":e==="ultrafast"||t==="Ultrafast"?"ultrafast":null}',
].join("");
const tierResolver = [
  'const errors={tierUnavailable:c=>Error("unsupported tier "+c)};',
  'function resolve(p,c,d,l){if("standard"===c)return null;if(d?.[c]!==!0)throw Error("host denied");',
  'let h={...d,[c]:!1},g=p?.serviceTiers?.find(e=>l.P(e.id,e.name)===c&&l.u(e.id,d)&&!l.u(e.id,h));',
  'if(null==g)throw errors.tierUnavailable(c);return g.id}',
].join("");

test("rspack service tier tools compare native policies without filtering catalog callers", async () => {
  const { logs, patch } = await installPatch();
  const access = patch(tierAccess);
  const resolver = patch(tierResolver);
  assert.ok(access, "the shared access check should be patched independently");
  assert.ok(resolver, "the thread resolver should be patched independently");
  const api = Function(`${access};return {u:s,P:l,W:i}`)();
  const resolve = Function(`${resolver};return resolve`)();
  // "vip" matches by name but its ID falls back to the Fast flag. With only
  // Ultrafast enabled it must fail the first check, not shadow the real tier.
  const route = { serviceTiers: [
    { id: "external" }, { id: "priority" }, { id: "vip", name: "Ultrafast" }, { id: "ultrafast" },
  ] };
  const enabled = Object.freeze(api.W({ requirements: null }));
  const disabled = { requirements: { featureRequirements: { fast_mode: false } } };
  const linked = api.W(disabled);
  const independent = api.W({ ...disabled, supportsIndependentSpeedModes: true });

  // Existing two-argument calls (including saved defaults and array callbacks) follow the route catalog.
  assert.equal(api.u.length, 2);
  assert.equal(api.u("fast", { fast: false }), true);
  assert.equal(api.u("ultrafast", null), true);
  for (const id of ["priority", "ultrafast", "external"]) assert.equal(api.u(id, linked), true);
  assert.deepEqual(["priority", "ultrafast", "external"].filter(api.u), ["priority", "ultrafast", "external"]);
  assert.equal(resolve(route, "fast", enabled, api), "priority");
  assert.equal(resolve({ serviceTiers: [{ id: "fast" }] }, "fast", enabled, api), "fast");
  assert.equal(resolve(route, "ultrafast", independent, api), "ultrafast");
  assert.equal(resolve(null, "standard", null, api), null);
  assert.throws(() => resolve(route, "fast", independent, api), /host denied/);
  assert.throws(() => resolve(route, "ultrafast", linked, api), /host denied/);
  assert.throws(() => resolve(route, "fast", null, api), /host denied/);
  for (const id of ["external", "ultrafast", "flex", "default"]) {
    assert.throws(() => resolve({ serviceTiers: [{ id }] }, "fast", enabled, api), /unsupported tier fast/);
  }
  assert.equal(patch(access), null);
  assert.equal(patch(resolver), null);

  // The compiler can fold constants and emit indirect calls independently.
  const anonymousAccess = [
    'const k="default-service-tier";',
    'function i(e){let t=e.requirements?.featureRequirements,r=t?.fast_mode!==!1;',
    'return{fast:r,ultrafast:e.supportsIndependentSpeedModes?t?.ultrafast_mode!==!1:r&&t?.ultrafast_mode!==!1}}',
    'function l(e,t){return e==="priority"||e==="fast"||t==="Fast"?"fast":e==="ultrafast"||t==="Ultrafast"?"ultrafast":null}',
    'const exp={u:function(e,t){if(null==e||"default"===e)return!0;if(null==t)return!1;let n=l(e);return"flex"===e||t[n??"fast"]},P:l,W:i};',
  ].join("");
  const indirectResolver = [
    'const errors={tierUnavailable:c=>Error("unsupported tier "+c)};',
    'function resolve(p,c,d,l){if("standard"===c)return null;if(d?.[c]!==!0)throw Error("host denied");',
    'let h={...d,[c]:!1},g=p?.serviceTiers?.find(e=>(0,l.P)(e.id,e.name)===c&&(0,l.u)(e.id,d)&&!(0,l.u)(e.id,h));',
    'if(null==g)throw errors.tierUnavailable(c);return g.id}',
  ].join("");
  const patchedAnonymous = patch(anonymousAccess);
  const patchedIndirect = patch(indirectResolver);
  assert.ok(patchedAnonymous, "anonymous inline access predicate should be patched");
  assert.ok(patchedIndirect, "indirect (0,mod.fn) thread resolver should be patched");
  assert.equal(patch(patchedAnonymous), null);
  assert.equal(patch(patchedIndirect), null);
  const anonApi = Function(`${patchedAnonymous};return exp`)();
  const resolveIndirect = Function(`${patchedIndirect};return resolve`)();
  assert.deepEqual(["priority", "ultrafast"].filter(anonApi.u), ["priority", "ultrafast"]);
  assert.equal(resolveIndirect(route, "fast", enabled, anonApi), "priority");
  assert.equal(resolveIndirect(route, "ultrafast", independent, anonApi), "ultrafast");
  assert.deepEqual(logs, []);
});

const tierHook = (call, fields) => [
  'function U(c,g,r,n,_){let a,u,{data:m,isPending:p,isLoadingError:x,refetch:f}=n(),',
  'b=!!_?.isLoading||g&&p,k=g&&!b&&x?f:void 0;',
  `c[3]!==m||c[4]!==b||c[5]!==g?(a=g&&!b&&null!=m?${call}:null,c[3]=m,c[4]=b,c[5]=g,c[6]=a):a=c[6];`,
  'let y=a;return c[7]!==b||c[8]!==y||c[9]!==k?',
  `(u={serviceTierAccess:y,isLoading:b${fields}},c[7]=b,c[8]=y,c[9]=k,c[10]=u):u=c[10],u}`,
].join("");

test("rspack service tier menu keeps catalog controls and cached loading/retry state", async () => {
  const { logs, patch } = await installPatch();
  const wrapper = 'function wrap(a,b){let x={serviceTierAccess:a,isLoading:b};return x}';
  assert.equal(patch(wrapper), null);
  for (const fields of [",retry:k", "", ",error:x,retry:k"]) {
    const source = tierHook(fields ? "r.W6(m)" : "(0,r.W6)(m)", fields) + wrapper;
    const patched = patch(source);
    assert.ok(patched?.endsWith(wrapper), "only the hook should be rewritten");
    assert.equal(patch(patched), null);
    const hook = Function(`${patched};return U`)();
    const cache = [], refetch = () => {};
    function render(eligible, query, account) {
      const run = () => hook(cache, eligible, { W6: value => value }, () => ({ refetch, ...query }), account);
      const result = run();
      assert.equal(run(), result, "unchanged renders reuse the compiler cache");
      assert.deepEqual(result.serviceTierAccess, { fast: true, ultrafast: true });
      return result;
    }
    // An account can still be loading after its query settles. A disabled
    // query on an API key can stay pending without blocking the menu.
    const loading = render(true, { isPending: false, isLoadingError: true }, { isLoading: true });
    assert.equal(loading.isLoading, true);
    assert.equal(loading.retry, undefined);
    const pending = render(true, { isPending: true });
    assert.equal(pending.isLoading, true);
    assert.equal(pending.retry, undefined);
    const failed = render(true, { isPending: false, isLoadingError: true });
    assert.equal(failed.isLoading, false);
    assert.equal(failed.retry, fields ? refetch : undefined);
    const ready = render(true, { isPending: false, data: { fast: false, ultrafast: false } });
    assert.equal(ready.isLoading, false);
    assert.equal(ready.retry, undefined);
    for (const isPending of [true, false]) {
      assert.equal(render(false, { isPending, data: null }).isLoading, false);
    }
  }
  const blockHook = [
    'function U(c,g,r,n,_){let a,u,k,{data:m,isPending:p,isLoadingError:x,refetch:f}=n(),b=!!_?.isLoading||g&&p;',
    'if(c[0]!==m||c[1]!==b||c[2]!==g){a=g&&!b&&null!=m?r.W6(m):null;c[0]=m;c[1]=b;c[2]=g;c[3]=a}else a=c[3];',
    'if(c[4]!==x||c[5]!==b||c[6]!==g){let ok=g&&!b&&x;k=ok?f:void 0;c[4]=x;c[5]=b;c[6]=g;c[7]=k}else k=c[7];',
    'return u={serviceTierAccess:a,isLoading:b,retry:k},u}',
  ].join("");
  const patchedBlock = patch(blockHook + wrapper);
  assert.ok(patchedBlock?.includes("/*codey-service-tier-state*/"), "React Compiler block-if hooks should patch cleanly");
  assert.ok(patchedBlock?.endsWith(wrapper));
  assert.equal(patch(patchedBlock), null);
  assert.deepEqual(logs, []);
});

test("rspack service tier gates skip ambiguous or drifted chunks and log once", async () => {
  const { logs, patch } = await installPatch();
  const hook = tierHook("r.W6(m)", ",retry:k");
  // A sibling gate can admit a chunk even if it lacks the menu query anchor.
  const unrelated = hook.replace("isPending:p", "isFetching:p");
  assert.equal(patch(tierAccess + unrelated), patch(tierAccess) + unrelated);
  const separateObjects = 'function A(a,b,q){let{isPending:p}=q(),y={foo:1,isLoading:p},x={serviceTierAccess:a,serviceTierSettings:b};return[x,y]}';
  assert.equal(patch(tierAccess + separateObjects), patch(tierAccess) + separateObjects);
  assert.deepEqual(logs, []);
  const crossFunction = 'function Bad(g,b,m,r){let a=g&&!b&&null!=m?r.W6(m):null;return a}function Wrap(y,b,q){let{isPending:p}=q();let u={serviceTierAccess:y,isLoading:b};return u}';
  for (const source of [
    tierAccess + tierAccess, tierAccess.replace("l(e);", "l(t);"),
    tierResolver + tierResolver, tierResolver.replace("!l.u", "!l.other"),
    hook + hook, hook.replace("r.W6(m)", "r.W6(other)"),
    hook.replace("isLoading:b", "isLoading:x"),
    crossFunction,
  ]) {
    const before = logs.length;
    assert.equal(patch(source), null);
    assert.equal(patch(source), null);
    assert.equal(logs.length, before + 1);
    assert.match(logs.at(-1).message, /matched [02] times/);
  }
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

test("rspack 26.1212 Ultra reasoning and hosted model/list gates work without isCustomModelProvider", async () => {
  const { logs, patch } = await installPatch();
  const url = "app://-/assets/async/130707.947216d3b0.js";
  const source = [
    'const q=({additionalAvailableModels:e,authMethod:t,enabledReasoningEfforts:n,hostId:r,includeUltraReasoningEffort:o=!0,limit:l,teamCatalog:a,conversationId:d},{get:m,queryClient:p,scope:h})=>{',
    'let{data:g}=m(S.I2,r,{enabled:!1}),w=null==g?null:f.Y$(g.config),M=null==d||null!=a?void 0:d.provider,T=null==M&&f.cc(w),L="string"==typeof w?.model_catalog_json?w.model_catalog_json:null;',
    'return{queryKey:["models","list",r],queryFn:async({queryKey:e,signal:t})=>{',
    'let o=s.V(h,r),i=[],a=null;',
    'do{t.throwIfAborted();let e=await o.sendRequest("model/list",{modelProvider:M,includeHidden:!0,cursor:a,limit:l??100},{priority:"interactive"});',
    'if(null!=l)return e;i.push(...e.data),a=e.nextCursor}while(null!=a)return{data:i,nextCursor:null}},',
    'select:({data:n,isTeamCatalog:r=!1})=>({autoModesEnabled:!f.isAuto(t)&&!T,includeUltraReasoningEffort:o&&m(j.JW,"1186680773"),models:n,isTeamCatalog:r})}};',
  ].join("");
  const patched = patch(source, url);
  assert.ok(patched?.includes("/*codey-third-party-ultra*/"));
  assert.ok(patched?.includes("/*codey-hosted-model-list*/"));
  assert.equal(patch(patched, url), null, "26.1212 model/list + ultra patch is idempotent");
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
    { Y$: (cfg) => cfg, cc: (cfg) => Boolean(cfg?.custom), isAuto: () => false },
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
  const snapshot = 'class N{constructor(h){this.host=h}async collect(e,t){let a=await this.host.collectAppStateSnapshot(e,t);return{fields:{event:"renderer_workload_snapshot",snap:a},workRoute:"/home",breadcrumbId:"b1"}}}';
  const patchedSnapshot = patch(snapshot);
  assert.ok(patchedSnapshot?.includes("/*codey-heartbeat-snapshot-skip*/"));
  assert.equal(patch(patchedSnapshot), null, "the heartbeat snapshot patch is idempotent");
  const Collector = Function(`${patchedSnapshot};return N`)();
  const calls = [];
  const collector = new Collector({ collectAppStateSnapshot: async (...args) => (calls.push(args), { ok: true }) });
  assert.deepEqual(await collector.collect("local", "heartbeat"), { fields: null, workRoute: null, breadcrumbId: "" });
  assert.deepEqual(calls, [], "the 30 s heartbeat no longer collects a snapshot");
  const manual = await collector.collect("local", "feedback");
  assert.equal(calls.length, 1, "other diagnostic reasons still collect snapshots");
  assert.equal(manual.workRoute, "/home");

  const interactions = 'class R{constructor(){this.activeInteractions=new Map}begin(E,n){return{cpuSampling:"dropped"===E||!0===n.backfilled?null:this.beginCpuSampling()}}beginCpuSampling(){return"sampling"}updateHeartbeat(e){if(e)null==this.heartbeatTimer&&(this.heartbeatTimer=setInterval(()=>{let e=this.now(),t=this.wallNow();for(let n of this.activeInteractions.values())this.recordHeartbeat(n,e,t)},1e3))}}';
  const Recorder = Function(`${patch(interactions)};return R`)();
  const recorder = new Recorder();
  assert.equal(recorder.begin("sampled", {}).cpuSampling, null);
  recorder.updateHeartbeat(true);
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
  assert.deepEqual(
    harvestedClasses.a.sort(),
    ["group", "group/project-source", "has-[[data-state=open]]:opacity-100"],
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

  const modalCss = "body:has(dialog:modal,[aria-modal=true]:not([data-state=closed])) .reopen-H8WhBg:popover-open{display:none}";
  const patchedModalCss = patch(modalCss, "app://-/assets/async/edfeaecba0db.css");
  assert.ok(patchedModalCss, "modal :has(...[data-state=closed]) stylesheet should be patched");
  assert.match(patchedModalCss, /body:has\(dialog:modal,\[data-codey-active-modal\]\) \.reopen-H8WhBg:popover-open\{display:none\}/);
  assert.equal(patch(patchedModalCss, "app://-/assets/async/edfeaecba0db.css"), null, "modal stylesheet patch is idempotent");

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
    'const r={c:(n)=>Array(n).fill(Symbol.for("react.memo_cache_sentinel"))},a={Fragment:"Fragment",jsx:(type,props,key)=>({type,props,key}),jsxs:(type,props,key)=>({type,props,key})};',
    'function CheckoutPersonalWebviewHost(searchArg,useCheckout,useCredit){let s=(0,r.c)(10),W=searchArg,N=useCheckout,z=useCredit,v="https://chatgpt.com",R="u1",k="a1";let F=JSON.stringify([R,k,v]),G=null!=W||N||z;return(0,a.jsx)(A,{chatGptOrigin:v,enabled:G,search:W},F)}',
    'function A(e){let u=(0,r.c)(15),{chatGptOrigin:c,enabled:d,search:h}=e,m="part",f="prewarm=1";if(!d)return null;let i=(0,a.jsx)("div",{"aria-hidden":!0,inert:!0,className:"pointer-events-none invisible fixed inset-0",children:(0,a.jsx)(W,{isPrewarm:!0,partition:m,search:f})}),l=null==h?null:(0,a.jsx)("div",{className:"fixed inset-0 z-30",children:(0,a.jsx)(W,{partition:m,search:h},h)});return(0,a.jsxs)(a.Fragment,{children:[i,l]})}',
    'function W(props){return props}',
  ].join("");
  const url = "app://-/assets/async/162421.3912ed600c.js";
  const patched = patch(source, url);
  assert.ok(patched, "CheckoutPersonalWebviewHost chunk should be patched");
  assert.ok(patched.includes("/*codey-personal-checkout-prewarm*/"));
  assert.equal(patch(patched, url), null, "the patch is idempotent");
  const { CheckoutPersonalWebviewHost: M, A } = Function(`${patched};return{CheckoutPersonalWebviewHost,A}`)();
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
  const pierreSource = "function k(){return{}}function render(){let a=1e5,t={workerFactory:k,poolSize:2,totalASTLRUCacheSize:100,mainThreadMaxCharacters:a};return t}";
  const patchedPierre = patch(pierreSource, pierreUrl);
  assert.ok(patchedPierre?.includes("/*codey-pierre-pool-size*/1"));
  assert.equal(patch(patchedPierre, pierreUrl), null);
  const pierreCfg = Function(`${patchedPierre};return render()`)();
  assert.equal(pierreCfg.poolSize, 1);
  assert.equal(pierreCfg.totalASTLRUCacheSize, 32);
  assert.equal(pierreCfg.mainThreadMaxCharacters, 100000);
  const smallerCache = patch(pierreSource.replace("CacheSize:100", "CacheSize:16"), pierreUrl);
  assert.equal(Function(`${smallerCache};return render()`)().totalASTLRUCacheSize, 16);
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
  const prefetchSource = `const frame={S:!1};function e_(){frame.S||(ea.x.prefetch(),function(){for(let e of(O.B.prefetch(),[O.G(),"general-settings","appearance","keyboard-shortcuts"]))en.OU(e).catch(()=>void 0);${prefetchPadding}Promise.all([t.e(1),t.e(2)]).then(()=>t("njHN")).catch(()=>void 0)}())}`;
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
  const orbitNavSource = prefetchSource + 'function run(eU,l,c,b,n,V){let O,H;let eZ=l._U(c.G,{name:"orbit.navigation"})?.isCapable;eU[18]!==eZ?(O=()=>{!frame.S&&eZ&&(b.$O.prefetch(),n.e(271496).then(()=>n("gjBn")).catch(()=>void 0),V.Wy().catch(()=>void 0))},H=[eZ],eU[18]=eZ,eU[19]=O,eU[20]=H):(O=eU[19],H=eU[20]);O();return H}';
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
  // The attempt can live in an earlier helper or in another chunk entirely.
  const attempt = 'function request(){return setTimeout(()=>{a.abort(Error("Timed out while fetching post-login Statsig bootstrap"))},1e4)}';
  const deadline = 'function login(){return setTimeout(()=>{b.abort(new E(reason,Error("Reached the post-login Statsig bootstrap deadline")))},62500)}';
  for (const input of [attempt, deadline, attempt + " ".repeat(27000) + deadline]) {
    const output = patch(input);
    const timers = Function("setTimeout", output + ";return [typeof request==='function'&&request(),typeof login==='function'&&login()]")((_, ms) => ms);
    assert.deepEqual(timers, [input.includes(attempt) && 8000, input.includes(deadline) && 12000]);
    assert.equal(patch(output), null);
  }
  assert.equal(patch(attempt.replace("1e4", "4000") + deadline.replace("62500", "9000")), null);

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
      '"default-service-tier"',
      '"renderer_workload_snapshot"',
      ".collectAppStateSnapshot(",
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
        /supportsIndependentSpeedModes|renderer_workload_snapshot/,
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

test("renderer patch failure cache does not reuse a same-sized newer asset", async () => {
  const { logs, patch } = await installPatch();
  const incompatibleSource = [
    "prefix",
    "supportsIndependentSpeedModes",
    "ultrafast_mode",
    '"default-service-tier"',
    "suffix",
  ].join(" ");
  const url = "app://-/assets/async/49792.d8d33ace73.js";
  assert.equal(patch(incompatibleSource, url), null);
  const changedSource = `prefiy${incompatibleSource.slice("prefix".length)}`;
  assert.equal(changedSource.length, incompatibleSource.length);
  assert.equal(patch(changedSource, url), null);
  assert.equal(logs.length, 2, "the same-sized asset must get a fresh incompatibility result");
});

test("only the latest-thread fork action checks inherited effort, even when other actions share the chunk", async () => {
  const { patch, logs } = await installPatch();
  const source = [
    'const label="forkConversationActions.forkConversation";',
    'async function fork(e,r,i,d,{sourceConversationId:t,sourceWorkspaceRoot:n}){',
    'let s=null,l=await i.getThreadExecutionState(t),u=await d.y(e,r,{sourceConversationId:t,cwd:n??void 0,workspaceRoots:null==n?void 0:[n],collaborationMode:s,model:l?.latestModel||void 0,reasoningEffort:l?.latestReasoningEffort??null});return u}',
    'function explicit(l){return{model:l?.latestModel,reasoningEffort:l?.latestReasoningEffort??null}}',
  ].join("");
  const patched = patch(source);
  assert.ok(patched?.includes("/*codey-fork-effort*/"));
  assert.equal(patch(patched), null);
  const { fork, explicit } = Function(`${patched};return{fork,explicit}`)();
  const state = { latestModel: "route/astra", latestReasoningEffort: "minimal" };
  const rpc = { getThreadExecutionState: async () => state };
  const run = () => fork({}, "local", rpc, { y: (_scope, _host, args) => args }, { sourceConversationId: "parent", sourceWorkspaceRoot: "/repo" });
  assert.equal((await run()).reasoningEffort, "minimal");
  globalThis.__codeyModelWhitelistPatch = {
    async hostedForkEffort(...args) {
      assert.deepEqual(args, [rpc, "local", "parent", state]);
      return "high";
    },
  };
  assert.deepEqual(await run(), { sourceConversationId: "parent", cwd: "/repo", workspaceRoots: ["/repo"], collaborationMode: null, model: "route/astra", reasoningEffort: "high" });
  assert.equal(explicit(state).reasoningEffort, "minimal");
  assert.deepEqual(logs, []);
});

test("hosted composer sends pass through the portable handoff gate", async () => {
  const { logs, patch } = await installPatch();
  const followUp = "async function f(e,n,i,o){let l=d.V(e,n),m=await l.getFollowUpContext(i,!0);return f=await l.sendFollowUpMessage(i,{...o,useUserMessageAdmission:c(e,n),writingBlockContextPrepared:m!=null}),f}";
  const turnStart = "async function f(e,n,r,a){let c=d.V(e,n),s=await c.getFollowUpContext(r,!0),u=a.request.additionalContext;return await c.startTurn(r,{...a,context:{...a.context,onRequestDispatched:a.context?.onRequestDispatched},request:{...a.request}})}async function p(e,n,r,a){let s=d.V(e,n);await s.startEmptyTurn(r,a)}";
  const cases = [
    ["app://-/assets/async/49792.d8d33ace73.js", followUp, "sendFollowUpMessage", { prompt: "hi" }],
    ["app://-/assets/async/102734.cdd4b920b9.js", turnStart, "startTurn", { request: { input: [] } }],
  ];
  for (const [url, source, method, options] of cases) {
    const patched = patch(source, url);
    assert.ok(patched?.includes(`"${method}",`), method);
    assert.equal(patch(patched, url), null, `${method} patch is idempotent`);
    const calls = [];
    const rpc = { getFollowUpContext: async () => null, [method]: async (...args) => { calls.push(["native", ...args]); return "sent"; } };
    const run = Function("d", "c", `${patched};return f`)({ V: () => rpc }, () => true);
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
      assert.equal(await run({}, "ssh:host", "remote", options), "sent");
    } finally {
      delete globalThis.__codeyModelWhitelistPatch;
    }
    assert.deepEqual(
      calls.map(([kind, name]) => (kind === "gate" ? `gate:${name}` : kind)),
      ["native", `gate:${method}`, "native", "native"],
    );
  }
  const lock = "function t(e){return!r.has(e)&&(r.add(e),!0)}";
  assert.equal(patch(lock, "app://-/assets/async/999999.be4319076981.js"), null);

  // Hosted interruptConversation routes through hostedTurnCall too.
  const interruptUrl = "app://-/assets/async/448563.52dbe3f1e8.js";
  const interruptSource = 'async function stop(e,{conversationId:t,hostId:n,initiatedBy:s,client:o,expectedTurnId:l}){return await (o??r.V(e,n??e.get(i.n9,t))).interruptConversation(t,"user"===s?"user-stop":"system",l)}';
  const patchedInterrupt = patch(interruptSource, interruptUrl);
  assert.ok(patchedInterrupt?.includes("/*codey-hosted-interrupt*/"));
  assert.equal(patch(patchedInterrupt, interruptUrl), null, "hosted interrupt patch is idempotent");
  const stopCalls = [];
  const stopRpc = { interruptConversation: async (...args) => { stopCalls.push(["native", ...args]); return "turn-stop"; } };
  const runStop = Function("r", "i", `${patchedInterrupt};return stop`)({ V: () => stopRpc }, { n9: "host" });
  globalThis.__codeyModelWhitelistPatch = {
    hostedTurnCall: async (target, name, threadId, reason, expectedTurnId) => {
      stopCalls.push(["gate", name, threadId, reason, expectedTurnId]);
      return target[name](threadId, reason, expectedTurnId);
    },
  };
  try {
    assert.equal(await runStop({}, { conversationId: "t1", hostId: "local", initiatedBy: "user", expectedTurnId: "turn-9" }), "turn-stop");
    let lookups = 0;
    const store = { get: () => { lookups++; return "ssh:host"; } };
    assert.equal(await runStop(store, { conversationId: "t2", initiatedBy: "system", expectedTurnId: "turn-2" }), "turn-stop");
    assert.equal(lookups, 1);
  } finally {
    delete globalThis.__codeyModelWhitelistPatch;
  }
  assert.deepEqual(stopCalls, [
    ["gate", "interruptConversation", "t1", "user-stop", "turn-9"],
    ["native", "t1", "user-stop", "turn-9"],
    ["native", "t2", "system", "turn-2"],
  ]);
  assert.deepEqual(logs, []);
});

test("rspack 26.1123.91003 patches fix breadcrumb ResizeObserver loop, turn-diff telemetry, customAvatars slimming, paste cap, project sort, Bluetooth dictation, browser sidebar disposal, and question auto-resolve", async () => {
  const { logs, patch } = await installPatch();
  const mainChunkUrl = "app://-/assets/async/400187.b2bf646938.js";

  // (a) File breadcrumb ResizeObserver subpixel guard (#62669)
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
    'function makeDiff(s,git,vis,enabled){let x=s.getTurnDiffContext,X=!0,Z=new Map,b=s.host(s),en=()=>{if(!X||!enabled()||"last-turn-only"===s.get(s.mode))return null;let n=s.account(s,b,"turn_diff");return null!=n&&s.flag(s,"586515394")?n:null},',
    'drop=r=>git.request({method:"turn-diff-capture-complete",params:{capture:r,operationSource:"turn_diff_analytics"}});',
    'return{start(n,r){let i=en();if(null==i||null==s.get(s.events).submitCodexAnalyticsEvent)return;Z.set(r,{capture:x(n,r).then(()=>git.request({method:"turn-diff-capture-start",params:{operationSource:"turn_diff_analytics"}})),visualizationSnapshot:vis()})},',
    'async complete(r){let a=Z.get(r);if(null==a)return;let[u,d]=await Promise.all([a.capture,a.visualizationSnapshot]);if(null==u)return;await drop(u)},',
    'review(){return git.request({method:"turn-diff-capture-start",params:{operationSource:"review_model"}})},size(){return Z.size}}}',
  ].join("");
  const patchedTurnDiff = patch(turnDiffSource, mainChunkUrl);
  assert.ok(patchedTurnDiff?.includes("/*codey-turn-diff-analytics-skip*/"));
  assert.equal(patch(patchedTurnDiff, mainChunkUrl), null);
  const runTurnDiff = async (source) => {
    const calls = [];
    const diff = Function(`${source};return makeDiff`)()(
      {
        getTurnDiffContext: async () => calls.push("context"),
        host: () => "local", get: () => ({ submitCodexAnalyticsEvent() {} }),
        account: () => { calls.push("account"); return {}; }, flag: () => true,
      },
      { request: async ({ method, params }) => calls.push([method, params.operationSource]) },
      async () => calls.push("visualization"),
      () => true,
    );
    diff.start("thread", "turn");
    await diff.complete("turn");
    await diff.review();
    return { calls, size: diff.size() };
  };
  const review = ["turn-diff-capture-start", "review_model"];
  assert.deepEqual(await runTurnDiff(turnDiffSource), {
    calls: ["account", "context", "visualization", ["turn-diff-capture-start", "turn_diff_analytics"],
      ["turn-diff-capture-complete", "turn_diff_analytics"], review],
    size: 1,
  });
  assert.deepEqual(await runTurnDiff(patchedTurnDiff), { calls: [review], size: 0 });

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
  const pasteUrl = "app://-/assets/async/317556.a14ce6ed3d.js";
  const pasteSource = 'const exports={KO:()=>5e3,tR:()=>25e3,I2:()=>"wsl"};';
  const patchedPaste = patch(pasteSource, pasteUrl);
  assert.ok(patchedPaste?.includes("/*codey-paste-attachment-threshold*/5e5"));
  assert.equal(patch(patchedPaste, pasteUrl), null);
  assert.equal(Function(`${patchedPaste};return exports.KO()`)(), 500_000);

  // (f) Sidebar projectGroups updated_at recency sort (#31836)
  const sampleGroups = [
    { projectId: "older", threadKeys: ["t-old"] },
    { projectId: "empty-a", threadKeys: [] },
    { projectId: "newest", threadKeys: ["t-mid", "t-latest"] },
    { projectId: "empty-b", threadKeys: [] },
  ];
  const recencyByKey = { "t-old": 100, "t-mid": 250, "t-latest": 900 };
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
    "function createLspQuery(i,s,l,u){",
    "const a={un:(_u,fn)=>fn,vU:(_u,fn)=>fn},d={u:null};",
    'let h=(0,a.un)(d.u,(e,{get:t})=>{let n=t(s.kA,e);return"connected"===t(n.state$)||!(0,l.C)(e)&&t(n.error$)?.code==="login-required"&&null!=t(n.appServerVersion$)}),f=(0,a.vU)(d.u,(e,{get:t})=>{let n=u.appServices?.lsp,r=t(s.kA,e),a=t(h,e)?{connected:t(r.revision$)}:{offline:t(r.disconnectCount$)};return{queryKey:["lsp-configured-languages",e,a],queryFn:null==n?i.hT:()=>n.configuredLanguageIds(e),staleTime:1/0}});',
    "return{h,f}}",
  ].join("");
  const patchedLsp = patch(lspSource, mainChunkUrl);
  assert.ok(patchedLsp?.includes("/*codey-lsp-durable-host-skip*/"));
  assert.equal(patch(patchedLsp, mainChunkUrl), null);
  new vm.Script(patchedLsp);
  const lspProbes = [];
  const createLspQuery = Function(`${patchedLsp};return createLspQuery`)();
  const lspModule = createLspQuery(
    { hT: skipToken },
    { kA: "connAtom" },
    { C: (host) => host === "durable" || host.startsWith("durable:") },
    { appServices: { lsp: { configuredLanguageIds: async (host) => { lspProbes.push(host); return host.startsWith("durable") ? ["latex"] : ["typescript"]; } } } },
  );
  let disconnectReads = 0;
  const makeGetter = (records, mod = lspModule) => {
    const get = (atom, host) => {
      if (atom === mod.h) return mod.h(host, { get });
      if (atom === "connAtom") return records[host];
      if (atom && typeof atom === "object" && "disconnect" in atom) {
        disconnectReads += 1;
        return atom.disconnect;
      }
      return atom;
    };
    return get;
  };
  const offlineDurable = lspModule.f("durable", {
    get: makeGetter({
      durable: { state$: "disconnected", error$: { code: "auth" }, disconnectCount$: { disconnect: 9 }, revision$: 0, appServerVersion$: null },
    }),
  });
  assert.deepEqual(offlineDurable.queryKey, ["lsp-configured-languages", "durable", "offline"]);
  assert.equal(offlineDurable.staleTime, Infinity);
  assert.deepEqual(await offlineDurable.queryFn(), []);
  assert.equal(disconnectReads, 0, "disconnected durable host must not subscribe to disconnectCount$");
  assert.deepEqual(lspProbes, []);

  const connectedDurable = lspModule.f("durable", {
    get: makeGetter({
      durable: { state$: "connected", error$: null, disconnectCount$: { disconnect: 9 }, revision$: 3, appServerVersion$: "1" },
    }),
  });
  assert.deepEqual(connectedDurable.queryKey, ["lsp-configured-languages", "durable", { connected: 3 }]);
  assert.deepEqual(await connectedDurable.queryFn(), ["latex"]);
  assert.equal(disconnectReads, 0);
  assert.deepEqual(lspProbes, ["durable"]);

  const offlineLocal = lspModule.f("local", {
    get: makeGetter({
      local: { state$: "disconnected", error$: null, disconnectCount$: { disconnect: 2 }, revision$: 1, appServerVersion$: null },
    }),
  });
  assert.deepEqual(offlineLocal.queryKey, ["lsp-configured-languages", "local", { offline: 2 }]);
  assert.deepEqual(await offlineLocal.queryFn(), ["typescript"]);
  assert.equal(disconnectReads, 1);

  const connectedLocal = lspModule.f("local", {
    get: makeGetter({
      local: { state$: "connected", error$: null, disconnectCount$: { disconnect: 2 }, revision$: 5, appServerVersion$: "1" },
    }),
  });
  assert.deepEqual(connectedLocal.queryKey, ["lsp-configured-languages", "local", { connected: 5 }]);
  assert.deepEqual(await connectedLocal.queryFn(), ["typescript"]);
  assert.deepEqual(lspProbes, ["durable", "local", "local"]);

  const noLspModule = createLspQuery(
    { hT: skipToken },
    { kA: "connAtom" },
    { C: (host) => host === "durable" },
    { appServices: { lsp: null } },
  );
  const noLspDurable = noLspModule.f("durable", {
    get: makeGetter({
      durable: { state$: "disconnected", error$: null, disconnectCount$: { disconnect: 1 }, revision$: 0, appServerVersion$: null },
    }, noLspModule),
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
    "function shouldCollapse(input){",
    "let e=input.isTurnInProgress,t=input.assistantItem,n=input.hasSteps,r=\"final_answer\"===t.phase;",
    'let i,p,extra=!1,m=Object({isTurnInProgress:e,assistantItem:t,hasSteps:n}),enabled=!0,{agentActivityItems:a,workedForItem:b}=(i=enabled&&!extra&&(r||n&&null==t.phase&&"async"!==t.delivery&&null==t.requestUserInputAsync),p=!extra&&(!e||extra||i)?[1]:[],{agentActivityItems:p,workedForItem:null});',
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
      "globalThis.__codeyDisposeBrowserSidebarConversation=__id=>{this.removeConversationTabs(__id),this.emitMediaChange()}",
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

  // (g.3) AI question cards share the same state handler for snapshots and updates.
  const autoResolveSource = [
    "function mount(tl,eY,t,atom){",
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
    let disposed = 0;
    globalThis.__codeyAppServices = {
      requestUserInputAutoResolution: {
        snooze(arg) {
          snoozedCalls.push(arg);
          return { [Symbol.dispose]() { disposed++; } };
        },
      },
    };
    const handle = Function(`${patchedAutoResolve};return mount`)()(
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
    assert.equal(disposed, 1);
    assert.deepEqual(storeState.get("local:conv-1").resolutionState, { status: "scheduled", deadlineMs: 99999 });
    const snapshot = (status) => handle({
      type: "request-user-input-auto-resolution-snapshot",
      hostId: "local",
      pendingRequests: [{ conversationId: "conv-1", requestId: "req-1", resolutionState: { status } }],
    });
    snapshot("snoozed");
    assert.deepEqual(storeState.get("local:conv-1"), {
      requestId: "req-1",
      resolutionState: { status: "snoozed" },
    });
    assert.equal(snoozedCalls.length, 1);
    handle({
      type: "request-user-input-auto-resolution-changed", hostId: "local",
      change: { kind: "removed", conversationId: "conv-1", requestId: "req-1" },
    });
    snapshot("waiting-for-inactivity");
    assert.equal(snoozedCalls.length, 2);
    assert.equal(disposed, 2);
    snapshot("scheduled");
    assert.equal(storeState.get("local:conv-1").resolutionState.status, "scheduled");
    assert.equal(snoozedCalls.length, 2);
  } finally {
    delete globalThis.__codeyAppServices;
  }

  assert.deepEqual(logs, []);
});

test("rspack ChatGPT mark-read uses the module enum even when a component variable shadows it (#66663)", async () => {
  const { logs, patch } = await installPatch();
  const activeMarkReadUrl = "app://-/assets/async/602126.63e70a5bde.js";
  const activeMarkReadSource = [
    "function createMarkReadEffect(o,a,c,u,d,h,X){",
    'const PIN_ERR=Symbol("pin and history disagree");',
    "function check(t,e,q,z,w){let p=z.current_node??t(d.Od,e);if(z.async_status!==X.Y.UNREAD||z.history_revision!==w)return q;let k=t(d.r4,e);return[PIN_ERR,p,k]}",
    "return function mount(y,f,v){",
    // 26.1215 的组件把未读状态模块的变量名复用于 effect 依赖数组。
    "let X=[f,v,y];",
    "let marker={isTranscriptVisible:v,dismiss:()=>y.get(h.m)?.dismissCurrent()};",
    "if(!v)return()=>{};",
    'let e=y.watch(e=>{let{get:t}=e,n=!0===t(o.$O);if(d.q(y,f,n),!n)return;let r=!1;return y.watch(e=>{let{get:t}=e;if(r)return;let n=t(d.jS,f);null!=n&&"tpp"!==t(d.uh,f)&&null!=t(c.chatGptConversationQueryById$,n).data&&(r=!0,null==y.get(a.sx,f)&&u.L4(y,n).catch(()=>{r=!1}))})});',
    "return()=>{e(),d.q(y,f,!1)}}}",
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
    r4: "asyncStatus",
    Od: "currentNode",
    q: (_scope, id, active) => { focusCalls.push([id, active]); },
  };
  const hMod = { m: "toast" };
  const XMod = { Y: { UNREAD: "unread" } };
  const mountMarkRead = createMarkReadEffect(oMod, aMod, cMod, uMod, dMod, hMod, XMod);

  // 1) Active chat: open once, clear on reply completion and delayed unread flip without duplicate calls.
  const chatScope = createReactiveScope({
    focused: true,
    "serverId:conv-1": "srv-1",
    "origin:conv-1": null,
    "asyncStatus:conv-1": null,
    "currentNode:conv-1": "m1",
    "manualUnread:conv-1": null,
    "convQuery:srv-1": { data: { id: "srv-1" } },
  });
  markReadImpl = async (scope) => {
    scope.set("asyncStatus", "conv-1", null);
  };
  const unmountChat = mountMarkRead(chatScope, "conv-1", true);
  await flushMicrotasks();
  assert.deepEqual(markReadCalls, ["srv-1"], "initial open marks read once");

  chatScope.set("currentNode", "conv-1", "m2");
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

  // 2) Work tpp conversation clears unread async status via L4(scope, convId) and skips when read.
  markReadCalls.length = 0;
  markReadImpl = async (scope, id) => {
    scope.set("asyncStatus", id, null);
  };
  const tppScope = createReactiveScope({
    focused: true,
    "serverId:tpp-1": "srv-tpp-1",
    "origin:tpp-1": "tpp",
    "asyncStatus:tpp-1": null,
    "currentNode:tpp-1": "t1",
    "manualUnread:tpp-1": null,
    "convQuery:srv-tpp-1": { data: { id: "srv-tpp-1" } },
  });
  const unmountTpp = mountMarkRead(tppScope, "tpp-1", true);
  await flushMicrotasks();
  assert.deepEqual(markReadCalls, [], "already-read tpp conversation does not call markRead");
  tppScope.set("asyncStatus", "tpp-1", "unread");
  await flushMicrotasks();
  assert.deepEqual(markReadCalls, ["tpp-1"], "unread tpp conversation clears unread status via convId");
  tppScope.set("convQuery", "srv-tpp-1", { data: { async_status: XMod.Y.UNREAD } });
  await flushMicrotasks();
  assert.deepEqual(markReadCalls, ["tpp-1", "tpp-1"], "server unread status also uses the module enum");
  unmountTpp();

  assert.deepEqual(logs, []);
});

test("rspack virtualized turn ResizeObserver coalesces callbacks per target on next animation frame (#67514/#67738)", async () => {
  const { logs, patch } = await installPatch();
  const url = "app://-/assets/async/352772.4e223101e9.js";
  const source = [
    'const TAG="transcript.flushMeasuredHeights";',
    'function mode(k){switch(k){case"latest-turn-follow-content":return 1}}',
    "function makeObserver(ny,n4){",
    "if(null!=ny.current)return ny.current;let e=new ResizeObserver(n4);return ny.current=e,e}",
  ].join("");
  const patched = patch(source, url);
  assert.ok(patched?.includes("/*codey-virtual-turn-ro-raf*/"));
  assert.equal(patch(patched, url), null, "virtualized turn ResizeObserver patch is idempotent");
  new vm.Script(patched);

  let roCallback = null;
  const observed = new Set();
  let disconnected = false;
  class FakeResizeObserver {
    constructor(cb) { roCallback = cb; }
    observe(target) { observed.add(target); }
    unobserve(target) { observed.delete(target); }
    disconnect() { disconnected = true; observed.clear(); }
    takeRecords() { return []; }
  }
  const rafQueue = new Map();
  let nextRaf = 1;
  const batches = [];
  const makeObserver = Function("ResizeObserver", "requestAnimationFrame", "cancelAnimationFrame", `${patched};return makeObserver`)(
    FakeResizeObserver,
    (cb) => { const id = nextRaf++; rafQueue.set(id, cb); return id; },
    (id) => { rafQueue.delete(id); },
  );
  const ro = makeObserver({ current: null }, (entries) => batches.push(entries));
  const elA = { id: "a" };
  const elB = { id: "b" };
  ro.observe(elA);
  ro.observe(elB);
  assert.equal(observed.size, 2);

  // Two bursts in the same frame coalesce to a single rAF with latest entry per target.
  roCallback([{ target: elA, h: 10 }, { target: elB, h: 20 }]);
  roCallback([{ target: elA, h: 35 }]);
  assert.equal(batches.length, 0, "callback must not run synchronously inside ResizeObserver");
  assert.equal(rafQueue.size, 1);

  // Unobserving elB before the frame fires drops its pending entry.
  ro.unobserve(elB);
  for (const cb of [...rafQueue.values()]) cb();
  rafQueue.clear();
  assert.deepEqual(batches, [[{ target: elA, h: 35 }]]);

  // Disconnecting cancels any scheduled frame and clears queued entries.
  roCallback([{ target: elA, h: 50 }]);
  assert.equal(rafQueue.size, 1);
  ro.disconnect();
  assert.equal(rafQueue.size, 0);
  assert.equal(disconnected, true);
  assert.deepEqual(logs, []);
});

test("rspack Git live-query storm guard applies exponential backoff and invalidates git metadata root (#67317)", async () => {
  const { logs, patch } = await installPatch();
  const url = "app://-/assets/async/448563.52dbe3f1e8.js";
  const source = [
    "function createGitLive(e,o,i,T){",
    "let n=new Map,c=new Map,d={};",
    "function S(t,r){",
    "let a=new AbortController;",
    'function s(s){if(a.signal.aborted||r.abortController!==a||n.get(t)!==r||null!=r.retryTimer)return;let o=(0,i.dx0)(s);r.retryTimer=setTimeout(()=>{r.retryTimer=null,n.get(t)===r&&(c.delete(r.subscriptionId),r.subscriptionId=`${t}:next`,r.generation=0,r.phase="idle",c.set(r.subscriptionId,r),S(t,r))},o?i.Nr6:1e3),o&&"review-summary"!==r.metadata.query.method?T(r):e.invalidateQueries({exact:!0,queryKey:r.query.queryKey})}',
    'r.abortController=a,"idle"===r.query.state.fetchStatus&&r.query.setState({fetchMeta:d,fetchStatus:"fetching"}),o.request({method:"subscribe-live-query"}).then(()=>s(),s)}',
    'o.subscribe("git-live-query-updated",t=>{let n=c.get(t.subscriptionId);if(null!=n&&n.metadata.query.method===t.method&&!(t.generation<n.generation)){n.phase=t.phase}});',
    'o.subscribe("git-live-query-failed",e=>{let t=c.get(e.subscriptionId);if(null==t||e.generation<t.generation)return;t.generation=e.generation,"complete"!==t.phase&&(t.phase="failed");let{query:n}=t;if(n.invalidate(),!n.isActive()||n.isStatic())return;let r=n.fetch(void 0,{cancelRefetch:!0});return r});',
    "return{n,c,S}}",
  ].join("");
  const patched = patch(source, url);
  assert.ok(patched?.includes("/*codey-git-live-query-updated*/"));
  assert.ok(patched?.includes("/*codey-git-live-query-storm-guard*/"));
  assert.ok(patched?.includes("/*codey-git-live-query-failed*/"));
  assert.equal(patch(patched, url), null, "#67317 Git live-query patch is idempotent");
  new vm.Script(patched);

  const timers = [];
  const invalidations = [];
  const idleMarked = [];
  const subs = new Map();
  let fetches = 0;
  let queryInvalidates = 0;
  const queryClient = { invalidateQueries: (arg) => invalidations.push(arg) };
  const gitWorker = {
    request: () => Promise.reject(new Error("spawn_failed: ENOENT")),
    subscribe: (name, fn) => subs.set(name, fn),
  };
  const createGitLive = Function("setTimeout", `${patched};return createGitLive`)((fn, ms) => {
    const id = timers.length + 1;
    timers.push({ id, fn, ms });
    return id;
  });
  const live = createGitLive(queryClient, gitWorker, { dx0: () => false, Nr6: 500 }, (entry) => idleMarked.push(entry));
  const entry = {
    subscriptionId: "sub-1",
    generation: 0,
    phase: "idle",
    retryTimer: null,
    metadata: { hostConfig: { id: "local" }, root: "/deleted/worktree", query: { method: "status-summary" } },
    query: {
      queryKey: ["git", "status-summary", "/deleted/worktree"],
      state: { fetchStatus: "idle" },
      setState: () => {},
      invalidate: () => { queryInvalidates += 1; },
      isActive: () => true,
      isStatic: () => false,
      fetch: () => { fetches += 1; return Promise.resolve(); },
    },
  };
  live.n.set("h1", entry);
  live.c.set("sub-1", entry);

  // Consecutive subscribe-live-query rejections back off exponentially: 1s, 2s, 4s, ..., capped at 60s.
  live.S("h1", entry);
  await Promise.resolve();
  assert.equal(timers[0].ms, 1000);
  assert.equal(invalidations.length, 1, "first failure still invalidates the query");

  timers[0].fn();
  await Promise.resolve();
  assert.equal(timers[1].ms, 2000);
  assert.equal(idleMarked.length, 1, "second failure marks idle instead of refetching storm");
  assert.equal(invalidations.length, 2, "second failure invalidates git metadata for the deleted root");
  assert.deepEqual(invalidations[1].queryKey, ["git", "metadata", "local"]);
  assert.equal(invalidations[1].predicate({ state: { data: { root: "/deleted/worktree" } } }), true);
  assert.equal(invalidations[1].predicate({ state: { data: { root: "/other/repo" } } }), false);

  timers[1].fn();
  await Promise.resolve();
  assert.equal(timers[2].ms, 4000);
  assert.equal(invalidations.length, 2, "metadata invalidation runs once on 2nd failure");

  // git-live-query-updated resets failure counter back to 0.
  subs.get("git-live-query-updated")({ subscriptionId: entry.subscriptionId, method: "status-summary", generation: 1, phase: "complete" });
  assert.equal(entry.__codeyGitFailures, 0);

  // git-live-query-failed allows 1st recovery fetch, then guards against refetch storms on >=2 failures.
  subs.get("git-live-query-failed")({ subscriptionId: entry.subscriptionId, generation: 2 });
  assert.equal(fetches, 1);
  subs.get("git-live-query-failed")({ subscriptionId: entry.subscriptionId, generation: 3 });
  assert.equal(fetches, 1, "second consecutive git-live-query-failed must not trigger immediate fetch");
  assert.equal(queryInvalidates, 2);
  assert.equal(invalidations.length, 3, "second consecutive git-live-query-failed invalidates git metadata root via stored QueryClient");
  assert.deepEqual(logs, []);

  // Partial sub-gate drift stays idempotent across passes instead of duplicating sibling gates.
  const drifted = source.replace("1e3),", "2e3),");
  const partial = patch(drifted, "app://-/assets/async/448563.deadbeef1234.js");
  assert.ok(partial?.includes("/*codey-git-live-query-updated*/"));
  assert.ok(partial?.includes("/*codey-git-live-query-failed*/"));
  assert.equal(
    patch(partial, "app://-/assets/async/448563.deadbeef1234.js"),
    null,
    "partial #67317 drift must remain idempotent on subsequent passes",
  );
});

test("file contents copy keeps the native cache, remote hosts and cloud workspaces separate", async () => {
  const { logs, patch } = await installPatch();
  const source = [
    'const action="workspace-file-copy-contents",o={P:args=>({queryKey:args})},s={D:{FIVE_SECONDS:5000}};',
    'function copy(e,{hostId:t,environmentId:n,executorAccess:u,path:c}){if(n)return "cloud";',
    'let d=o.P({hostId:t,path:c}),p=e.getQueryData(d.queryKey);return null!=p?l.E(p.contents):l.l(e.fetchQuery({...d,gcTime:s.D.FIVE_SECONDS}).then(({contents:e})=>e))}',
  ].join("");
  const patched = patch(source);
  assert.ok(patched?.includes("/*codey-file-copy*/"));
  assert.equal(patch(patched), null);
  assert.deepEqual(logs, []);
  const calls = [];
  const runtime = {
    copyLocalFileContents(path, copy) {
      calls.push(path);
      return path === "video.mp4" ? false : copy();
    },
  };
  const copy = vm.runInNewContext(`${patched};copy`, {
    __codeySharedRuntime: runtime, l: { E: text => text, l: promise => promise },
  });
  const client = {
    getQueryData: ({ path }) => path === "cached" ? { contents: "cached text" } : null,
    async fetchQuery({ queryKey, gcTime }) {
      assert.equal(gcTime, 5000);
      calls.push(`read:${queryKey.path}`);
      return { contents: "file text" };
    },
  };
  assert.equal(await copy(client, { hostId: "local", path: "video.mp4" }), false);
  assert.equal(await copy(client, { path: "cached" }), "cached text");
  assert.equal(await copy(client, { hostId: "local", path: "file" }), "file text");
  assert.equal(await copy(client, { hostId: "ssh", path: "remote" }), "file text");
  assert.equal(await copy(client, { environmentId: "cloud", path: "video.mp4" }), "cloud");
  assert.deepEqual(calls, ["video.mp4", "cached", "file", "read:file", "read:remote"]);
});

test("large single-line Pierre files use plain text and horizontal scroll without changing edits (#68919)", async () => {
  const { logs, patch } = await installPatch();
  const source = [
    'function editor(nG,e,sg,ns,iK){return{"data-pierre-editor-surface":nG.isReadOnly?void 0:"",',
    'disableWorkerPool:!0,onItemEditChange:e.onEdit,options:{...sg,...e.fileOptions,',
    'diffStyle:"split"===ns?"split":"unified",itemMetrics:{lineHeight:18},useTokenTransformer:!nG.isReadOnly||"markdown"===iK&&e.fileOptions.useTokenTransformer}}}',
  ].join("");
  const patched = patch(source);
  assert.ok(patched?.includes("/*codey-long-line-editor*/"));
  assert.equal(patch(patched), null);
  assert.equal(patch(source.replace("disableWorkerPool:!0", "disableWorkerPool:!1")), null);
  const render = Function(`${patched};return editor`)();
  const onEdit = () => {};
  const base = Object.freeze({ overflow: "wrap", tokenizeMaxLength: 100000, theme: "light" });
  const renderFile = (file, extra) => render(
    { file, isReadOnly: false, ...extra }, { fileOptions: {}, onEdit }, base, "split", "json",
  );
  const contents = JSON.stringify({ value: "x".repeat(4_145_729) });
  const file = Object.freeze({ contents });
  const large = renderFile(file);
  assert.equal(large.options.overflow, "scroll");
  assert.equal(large.options.tokenizeMaxLength, 0);
  assert.equal(large.options.theme, "light");
  assert.equal(large.options.useTokenTransformer, true);
  assert.equal(large.onItemEditChange, onEdit);
  assert.equal(large["data-pierre-editor-surface"], "");
  assert.equal(file.contents, contents);
  assert.equal(renderFile({ contents: contents + "\n" }).options.overflow, "scroll");
  for (const regular of [
    renderFile(null),
    renderFile({ contents: "x".repeat(1048575) }),
    renderFile({ contents: "x\r\n".repeat(400000) }),
    renderFile(file, { selectionReview: {} }),
    renderFile(file, { externalReview: {} }),
  ]) {
    assert.equal(regular.options.overflow, "wrap");
    assert.equal(regular.options.tokenizeMaxLength, 100000);
  }
  assert.deepEqual(logs, []);
});

test("native project labels and scroll measurements pass through untouched", async () => {
  const { logs, patch } = await installPatch();
  const labels = 'function label(g){return g.label||("remote"===g.projectKind?base(g.path):g.projectId)}const ids=["sidebarElectron.workspaceOptions","sidebarElectron.remoteProjectOptions"];';
  const restore = 'P.S("threadScroll.restore",()=>{let t=W.F(rail),r=initial;"top"===origin?r=t.range:null!=saved&&(r=Math.max(0,t.range-saved));return W.i(rail,r,t)});';
  assert.equal(patch(labels), null);
  assert.equal(patch(restore), null);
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

test("rspack ultra full-access confirmation gate short-circuits only when security shield is enabled", async () => {
  const { logs, patch } = await installPatch();
  const url = "app://-/assets/async/440541.547c4916e6.js";
  const source = [
    'function sU9s({agentMode:F,currentEffort:V,permissionProfileId:U,getNonFullAccessFallbackMode:W,setAgentMode:$,setModelAndReasoningEffort:_,openModal:qf,scope:R,Modal:x}){',
    'let G="full-access"===F,z=()=>!0,N=!1;',
    'return{selectComposerModelAndReasoningEffort:function(e,l,n,o){',
    'let i=async function(t){n();return _(e,l,t)},s=t=>{if(t)$(t);return i(o)};',
    'return "ultra"===l&&("ultra"!==V||N)?async function(){let a,t=null==U?G:(await R.getPermissions(U)).fullAccess;',
    'if(o?.current?.()===!1)return!1;if(!t)return s();',
    'let r=await (a=W(),new Promise(t=>{let b=()=>t(null);qf(R,x,{canContinue:null!=a&&z(),onClose:b,onContinueWithFullAccess:()=>t("full-access"),onContinueWithFallback:()=>t(z()?a:null)},{onDispose:b})}));',
    'return null!=r&&o?.current?.()!==!1&&("full-access"===r?i(o):s(r))}():i(o)}}}',
  ].join("");

  const patched = patch(source, url);
  assert.ok(patched?.includes("/*codey-ultra-full-access-confirm-skip*/"));
  assert.equal(patch(patched, url), null, "ultra full-access confirm patch is idempotent");
  assert.deepEqual(logs, []);

  const factory = Function(`${patched};return sU9s`)();
  const runCase = async ({ agentMode = "full-access", currentEffort = "high", targetEffort = "ultra", shield, getPermissions, current }) => {
    if (shield === undefined) delete globalThis.__codeySecurityWarningShield;
    else globalThis.__codeySecurityWarningShield = shield;
    const applied = [];
    const agentModeChanges = [];
    const modalCalls = [];
    let pickerClosed = 0;
    const hook = factory({
      agentMode,
      currentEffort,
      permissionProfileId: getPermissions ? "thread" : null,
      getNonFullAccessFallbackMode: () => "auto",
      setAgentMode: (mode) => agentModeChanges.push(mode),
      setModelAndReasoningEffort: async (model, effort) => {
        applied.push([model, effort]);
        return true;
      },
      openModal: (_scope, _Modal, props) => {
        modalCalls.push(props);
      },
      scope: { getPermissions },
      Modal: {},
    });
    const promise = hook.selectComposerModelAndReasoningEffort(
      "gpt-6-astra",
      targetEffort,
      () => {
        pickerClosed += 1;
      },
      { current },
    );
    return { applied, agentModeChanges, modalCalls, get pickerClosed() { return pickerClosed; }, promise };
  };

  // 开启「屏蔽完全访问安全提示」时直接保持完整访问权限切到 ultra，不打开弹窗。
  const skipped = await runCase({ shield: { enabled: true } });
  assert.equal(await skipped.promise, true);
  assert.deepEqual(skipped.applied, [["gpt-6-astra", "ultra"]]);
  assert.deepEqual(skipped.agentModeChanges, []);
  assert.equal(skipped.modalCalls.length, 0);
  assert.equal(skipped.pickerClosed, 1);
  let queries = 0;
  const stale = await runCase({
    shield: { enabled: true },
    getPermissions: async () => { queries++; return { fullAccess: true }; },
    current: () => false,
  });
  assert.equal(await stale.promise, false);
  assert.equal(queries, 1);
  assert.equal(stale.applied.length, 0);
  const fallback = await runCase({ shield: { enabled: false } });
  fallback.modalCalls[0].onContinueWithFallback();
  assert.equal(await fallback.promise, true);
  assert.deepEqual(fallback.agentModeChanges, ["auto"]);

  // 开关关闭或控制器未就绪时保留原生确认弹窗。
  for (const shield of [{ enabled: false }, undefined]) {
    const prompted = await runCase({ shield });
    assert.equal(prompted.modalCalls.length, 1);
    assert.deepEqual(prompted.applied, []);
    prompted.modalCalls[0].onContinueWithFullAccess();
    assert.equal(await prompted.promise, true);
    assert.deepEqual(prompted.applied, [["gpt-6-astra", "ultra"]]);
    assert.deepEqual(prompted.agentModeChanges, []);
  }

  // 非 ultra 目标或已在 ultra 档位或非 full-access 模式保持直接应用。
  for (const params of [
    { targetEffort: "high", shield: { enabled: false } },
    { currentEffort: "ultra", targetEffort: "ultra", shield: { enabled: false } },
    { agentMode: "auto", targetEffort: "ultra", shield: { enabled: false } },
  ]) {
    const direct = await runCase(params);
    assert.equal(await direct.promise, true);
    assert.equal(direct.modalCalls.length, 0);
  }
});

test("rspack 26.1212 bootstrap setAppServices export exposes desktop appServices early", async () => {
  const { logs, patch } = await installPatch();
  const entryUrl = "app://-/assets/348410.bfe3bfaedb.js";
  const source = "const host={h:null,s:null,setAppHost:function(e){this.h=e},setAppServices:function(e){this.s=e}};";
  const patched = patch(source, entryUrl);
  assert.ok(patched?.includes("/*codey-app-services-bootstrap*/globalThis.__codeyAppServices=e;"));
  assert.equal(patch(patched, entryUrl), null, "setAppServices bootstrap patch is idempotent");
  delete globalThis.__codeyAppServices;
  try {
    const host = Function(`${patched};return host`)();
    const services = { desktopApplication: { quit() {} } };
    host.setAppServices(services);
    assert.equal(globalThis.__codeyAppServices, services);
    assert.equal(host.s, services);
  } finally {
    delete globalThis.__codeyAppServices;
  }
  assert.deepEqual(logs, []);
});

test("rspack 26.1212 CSS patches restore Electron :hover rules (#68133) and scope unscoped menu :has() (#68113)", async () => {
  const { logs, patch } = await installPatch();
  const hoverCss = [
    "[data-codex-window-type=browser] .browser-only-layout{padding:8px}",
    "[data-codex-window-type=browser] .btn:hover{background:#eee}",
    "@media (hover:hover){[data-codex-window-type=browser] .card:hover .icon{opacity:1}}",
  ].join("");
  const patchedHover = patch(hoverCss, "app://-/assets/async/a1b2c3d4e5f6.css");
  assert.ok(patchedHover, "Electron hover stylesheet should be patched");
  assert.ok(
    patchedHover.includes("[data-codex-window-type=browser] .browser-only-layout{padding:8px}"),
    "non-hover browser-only layout rule must stay untouched",
  );
  assert.ok(
    patchedHover.includes(":is([data-codex-window-type=browser],[data-codex-window-type=electron]) .btn:hover{background:#eee}"),
    "hover rule must apply to both browser and electron window types",
  );
  assert.ok(
    patchedHover.includes("@media (hover:hover){:is([data-codex-window-type=browser],[data-codex-window-type=electron]) .card:hover .icon{opacity:1}}"),
    "nested @media hover rule must also be restored on electron",
  );
  assert.equal(patch(patchedHover, "app://-/assets/async/a1b2c3d4e5f6.css"), null, "#68133 hover CSS patch is idempotent");

  const menuCss = ":has(div:not([role=group]))~.sep-a,.foo,:has(div:not([role=group]))~.sep-b{display:block}.other{color:red}:has(div:not([role=group]))~.sep-c{margin:4px}";
  const patchedMenu = patch(menuCss, "app://-/assets/async/8d63f1a3628f.css");
  assert.ok(patchedMenu, "unscoped menu :has() stylesheet should be patched");
  assert.ok(patchedMenu.includes(":where([role=menu],[role=listbox]) :has(div:not([role=group]))~.sep-a"));
  assert.ok(patchedMenu.includes(",:where([role=menu],[role=listbox]) :has(div:not([role=group]))~.sep-b"));
  assert.ok(patchedMenu.includes("}:where([role=menu],[role=listbox]) :has(div:not([role=group]))~.sep-c"));
  assert.equal(patch(patchedMenu, "app://-/assets/async/8d63f1a3628f.css"), null, "#68113 menu :has() CSS patch is idempotent");
  assert.deepEqual(logs, []);
});

test("rspack 26.1212 reasoning effort clamp guards unsupported model values (#68120)", async () => {
  const { logs, patch } = await installPatch();
  const hookUrl = "app://-/assets/async/248810.60471c7895.js";
  const hookSource = [
    "function resolveHook({el,eb,eG,R}){",
    "let eK=el?.options,e$=R.r(eK,eb,eG)??eG,eB=eb?.models,eH=!1,eQ=!1,eY=!1;",
    "return{catalogDefaultModel:eb?.defaultModel??null,catalogModels:eB,isLoadingQueries:eH,isWaitingForFallback:eQ,modelSettings:e$}",
    "}",
  ].join("");
  const patchedHook = patch(hookSource, hookUrl);
  assert.ok(patchedHook?.includes("/*codey-supported-reasoning-clamp*/"));
  assert.equal(patch(patchedHook, hookUrl), null, "supported reasoning hook clamp is idempotent");
  new vm.Script(patchedHook);
  const resolveHook = Function(`${patchedHook};return resolveHook`)();
  const R = { r: () => null };
  const catalog = {
    defaultModel: {
      model: "gpt-6.1-sol",
      defaultReasoningEffort: "high",
      supportedReasoningEfforts: [{ reasoningEffort: "low" }, { reasoningEffort: "medium" }, { reasoningEffort: "high" }],
    },
    models: [
      {
        model: "gpt-6.1-sol",
        defaultReasoningEffort: "high",
        supportedReasoningEfforts: [{ reasoningEffort: "low" }, { reasoningEffort: "medium" }, { reasoningEffort: "high" }],
      },
      {
        model: "gpt-5.6-luna",
        defaultReasoningEffort: null,
        supportedReasoningEfforts: [{ reasoningEffort: "low" }, { reasoningEffort: "medium" }, { reasoningEffort: "high" }],
      },
      {
        model: "custom-ultra",
        defaultReasoningEffort: "ultra",
        supportedReasoningEfforts: [{ reasoningEffort: "none" }, { reasoningEffort: "high" }, { reasoningEffort: "ultra" }],
      },
    ],
  };

  assert.equal(
    resolveHook({ el: null, eb: catalog, eG: { model: "gpt-6.1-sol", reasoningEffort: "none", profile: null }, R }).modelSettings.reasoningEffort,
    "high",
    "unsupported none on GPT-6.1 Sol falls back to model defaultReasoningEffort",
  );
  assert.equal(
    resolveHook({ el: null, eb: catalog, eG: { model: "gpt-5.6-luna", reasoningEffort: "minimal", profile: null }, R }).modelSettings.reasoningEffort,
    "medium",
    "unsupported minimal with null defaultReasoningEffort falls back to medium",
  );
  const validInput = { model: "custom-ultra", reasoningEffort: "ultra", profile: null };
  assert.equal(
    resolveHook({ el: null, eb: catalog, eG: validInput, R }).modelSettings,
    validInput,
    "supported ultra keeps original object identity",
  );
  const validNone = { model: "custom-ultra", reasoningEffort: "none", profile: null };
  assert.equal(
    resolveHook({ el: null, eb: catalog, eG: validNone, R }).modelSettings,
    validNone,
    "supported none stays untouched",
  );
  const unloaded = { model: "gpt-6.1-sol", reasoningEffort: "none", profile: null };
  assert.equal(
    resolveHook({ el: null, eb: null, eG: unloaded, R }).modelSettings,
    unloaded,
    "unloaded catalog preserves selection until models arrive",
  );

  const zUrl = "app://-/assets/async/785732.4ce485c45f.js";
  const zSource = [
    'const r={U:"gpt-6.1-sol"};',
    "function i(e,t){return e?.find(e=>e.model===t)}",
    'const ER5p={Z:function({userSavedModelString:e,userSavedReasoningEffort:t,listModelsData:n}){let a=e?i(n?.models,e):n?.defaultModel??i(n?.models,r.U),s=a?.supportedReasoningEfforts?.map(e=>e.reasoningEffort),o=null!=t&&null!=s&&s.includes(t)?t:a?.defaultReasoningEffort;return{model:a?a.model:e??r.U,reasoningEffort:o??t??n?.defaultModel?.defaultReasoningEffort??"medium",profile:null,isLoading:!1}}};',
  ].join("");
  const patchedZ = patch(zSource, zUrl);
  assert.ok(patchedZ?.includes("/*codey-saved-reasoning-fallback-clamp*/"));
  assert.equal(patch(patchedZ, zUrl), null, "saved reasoning fallback clamp is idempotent");
  new vm.Script(patchedZ);
  const ER5p = Function(`${patchedZ};return ER5p`)();

  assert.equal(
    ER5p.Z({ userSavedModelString: "gpt-5.6-luna", userSavedReasoningEffort: "minimal", listModelsData: catalog }).reasoningEffort,
    "medium",
    "ER5p.Z must not fall back to unsupported minimal when defaultReasoningEffort is null",
  );
  assert.equal(
    ER5p.Z({ userSavedModelString: "gpt-6.1-sol", userSavedReasoningEffort: "none", listModelsData: catalog }).reasoningEffort,
    "high",
    "ER5p.Z uses supported defaultReasoningEffort when saved value is unsupported",
  );
  assert.equal(
    ER5p.Z({ userSavedModelString: "custom-ultra", userSavedReasoningEffort: "ultra", listModelsData: catalog }).reasoningEffort,
    "ultra",
    "ER5p.Z preserves supported saved reasoningEffort",
  );
  assert.equal(
    ER5p.Z({ userSavedModelString: "gpt-6.1-sol", userSavedReasoningEffort: "high", listModelsData: null }).reasoningEffort,
    "high",
    "ER5p.Z preserves saved effort when listModelsData has not loaded yet",
  );
  assert.deepEqual(logs, []);
});

test("rspack 26.1212 review regressions: null modelSettings, non-Z clamp key, Git disconnect/reset, and comma-merged/layer CSS", async () => {
  const { logs, patch } = await installPatch();

  // 1) Nullish resolved modelSettings must not throw when listData.models is non-empty.
  const hookUrl = "app://-/assets/async/248810.60471c7895.js";
  const hookSource = [
    "function resolveHook({el,eb,eG,R}){",
    "let eK=el?.options,e$=R.r(eK,eb,eG)??eG,eB=eb?.models,eH=!1,eQ=!1,eY=!1;",
    "return{catalogDefaultModel:eb?.defaultModel??null,catalogModels:eB,isLoadingQueries:eH,isWaitingForFallback:eQ,modelSettings:e$}",
    "}",
  ].join("");
  const patchedHook = patch(hookSource, hookUrl);
  const resolveHook = Function(`${patchedHook};return resolveHook`)();
  const catalog = {
    defaultModel: {
      model: "gpt-6.1-sol",
      defaultReasoningEffort: "high",
      supportedReasoningEfforts: [{ reasoningEffort: "low" }, { reasoningEffort: "high" }],
    },
    models: [
      {
        model: "gpt-6.1-sol",
        defaultReasoningEffort: "high",
        supportedReasoningEfforts: [{ reasoningEffort: "low" }, { reasoningEffort: "high" }],
      },
    ],
  };
  assert.equal(
    resolveHook({ el: null, eb: catalog, eG: null, R: { r: () => null } }).modelSettings,
    null,
    "nullish modelSettings must short-circuit without throwing TypeError",
  );
  assert.equal(
    resolveHook({ el: null, eb: catalog, eG: undefined, R: { r: () => undefined } }).modelSettings,
    undefined,
  );

  // 2) Saved reasoning fallback clamp matches non-Z export keys (e.g. eS:function(...)).
  const nonZUrl = "app://-/assets/async/785732.9999999999.js";
  const nonZSource = [
    'const r={U:"gpt-6.1-sol"};',
    "function i(e,t){return e?.find(e=>e.model===t)}",
    'const M={eS:function({userSavedModelString:e,userSavedReasoningEffort:t,listModelsData:n}){let a=e?i(n?.models,e):n?.defaultModel??i(n?.models,r.U),s=a?.supportedReasoningEfforts?.map(e=>e.reasoningEffort),o=null!=t&&null!=s&&s.includes(t)?t:a?.defaultReasoningEffort;return{model:a?a.model:e??r.U,reasoningEffort:o??t??n?.defaultModel?.defaultReasoningEffort??"medium",profile:null,isLoading:!1}}};',
  ].join("");
  const patchedNonZ = patch(nonZSource, nonZUrl);
  assert.ok(patchedNonZ?.includes("/*codey-saved-reasoning-fallback-clamp*/"));
  assert.equal(patch(patchedNonZ, nonZUrl), null);
  const M = Function(`${patchedNonZ};return M`)();
  assert.equal(
    M.eS({ userSavedModelString: "gpt-6.1-sol", userSavedReasoningEffort: "none", listModelsData: catalog }).reasoningEffort,
    "high",
  );

  // 3) Git storm guard: isDisc===true on review-summary preserves native branch and never increments failures;
  //    subsequent git-live-query-updated resets __codeyGitFailures back to 0.
  const gitUrl = "app://-/assets/async/448563.52dbe3f1e8.js";
  const gitSource = [
    "function createGitLive(e,o,i,T){",
    "let n=new Map,c=new Map,d={};",
    "function S(t,r){",
    "let a=new AbortController;",
    'function s(s){if(a.signal.aborted||r.abortController!==a||n.get(t)!==r||null!=r.retryTimer)return;let o=(0,i.dx0)(s);r.retryTimer=setTimeout(()=>{r.retryTimer=null,n.get(t)===r&&(c.delete(r.subscriptionId),r.subscriptionId=`${t}:next`,r.generation=0,r.phase="idle",c.set(r.subscriptionId,r),S(t,r))},o?i.Nr6:1e3),o&&"review-summary"!==r.metadata.query.method?T(r):e.invalidateQueries({exact:!0,queryKey:r.query.queryKey})}',
    'r.abortController=a,"idle"===r.query.state.fetchStatus&&r.query.setState({fetchMeta:d,fetchStatus:"fetching"}),o.request({method:"subscribe-live-query"}).then(()=>s(),s)}',
    'o.subscribe("git-live-query-updated",t=>{let n=c.get(t.subscriptionId);if(null!=n&&n.metadata.query.method===t.method&&!(t.generation<n.generation)){n.phase=t.phase}});',
    'o.subscribe("git-live-query-failed",e=>{let t=c.get(e.subscriptionId);if(null==t||e.generation<t.generation)return;t.generation=e.generation,"complete"!==t.phase&&(t.phase="failed");let{query:n}=t;if(n.invalidate(),!n.isActive()||n.isStatic())return;let r=n.fetch(void 0,{cancelRefetch:!0});return r});',
    "return{n,c,S}}",
  ].join("");
  const patchedGit = patch(gitSource, gitUrl);
  const timers = [];
  const invalidations = [];
  const idleMarked = [];
  const gitSubs = new Map();
  let mode = "disconnect";
  const createGitLive = Function("setTimeout", `${patchedGit};return createGitLive`)((fn, ms) => {
    const id = timers.length + 1;
    timers.push({ id, fn, ms });
    return id;
  });
  const live = createGitLive(
    { invalidateQueries: (arg) => invalidations.push(arg) },
    {
      request: () => (
        mode === "ok"
          ? new Promise(() => {})
          : Promise.reject(new Error(mode === "disconnect" ? "worker_disconnected" : "spawn_failed"))
      ),
      subscribe: (name, fn) => gitSubs.set(name, fn),
    },
    { dx0: (err) => err?.message === "worker_disconnected", Nr6: 500 },
    (entry) => idleMarked.push(entry),
  );
  const reviewEntry = {
    subscriptionId: "sub-review",
    generation: 0,
    phase: "idle",
    retryTimer: null,
    metadata: { hostConfig: { id: "local" }, root: "/repo", query: { method: "review-summary" } },
    query: { queryKey: ["git", "review-summary", "/repo"], state: { fetchStatus: "idle" }, setState() {}, invalidate() {}, isActive: () => true, isStatic: () => false, fetch: () => Promise.resolve() },
  };
  live.n.set("r1", reviewEntry);
  live.c.set("sub-review", reviewEntry);

  // Three disconnects on review-summary must use Nr6 delay, never increment failures, never call idleFn, never invalidate git metadata.
  for (let i = 0; i < 3; i += 1) {
    if (i === 0) live.S("r1", reviewEntry);
    else timers.at(-1).fn();
    await Promise.resolve();
    assert.equal(timers.at(-1).ms, 500);
    assert.equal(reviewEntry.__codeyGitFailures || 0, 0);
    assert.equal(idleMarked.length, 0);
    assert.deepEqual(invalidations.at(-1), { exact: true, queryKey: ["git", "review-summary", "/repo"] });
  }
  // Real spawn error increments failures, then a healthy git-live-query-updated event resets __codeyGitFailures to 0.
  mode = "spawn";
  timers.at(-1).fn();
  await Promise.resolve();
  assert.equal(reviewEntry.__codeyGitFailures, 1);
  mode = "ok";
  timers.at(-1).fn();
  gitSubs.get("git-live-query-updated")({ subscriptionId: reviewEntry.subscriptionId, method: "review-summary", generation: 1, phase: "complete" });
  assert.equal(reviewEntry.__codeyGitFailures, 0, "git-live-query-updated must reset __codeyGitFailures");

  // 4) CSS patch: comma-merged browser layout + hover selector only rewrites hover branch; @layer block-start :has() is scoped.
  const mergedCss = "[data-codex-window-type=browser] .row,[data-codex-window-type=browser] .row:hover{color:red}";
  const patchedMerged = patch(mergedCss, "app://-/assets/async/a1b2c3d4e501.css");
  assert.ok(patchedMerged);
  assert.ok(
    patchedMerged.includes(
      "[data-codex-window-type=browser] .row,:is([data-codex-window-type=browser],[data-codex-window-type=electron]) .row:hover{color:red}",
    ),
  );
  assert.equal(patch(patchedMerged, "app://-/assets/async/a1b2c3d4e501.css"), null);

  const layerCss = "@layer utilities{:has(div:not([role=group]))~.sep-layer{display:block}}";
  const patchedLayer = patch(layerCss, "app://-/assets/async/a1b2c3d4e502.css");
  assert.ok(patchedLayer);
  assert.ok(
    patchedLayer.includes(
      "@layer utilities{:where([role=menu],[role=listbox]) :has(div:not([role=group]))~.sep-layer{display:block}}",
    ),
  );
  assert.equal(patch(patchedLayer, "app://-/assets/async/a1b2c3d4e502.css"), null);
  assert.deepEqual(logs, []);
});
