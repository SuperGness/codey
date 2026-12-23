import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const patchSource = await readFile(new URL("../backend/src/renderer_asset_patch.js", import.meta.url), "utf8");
const url = "app://-/assets/async/76344.88a5c21495.js";
const marker = "/*codey-local-quota-gate*/";

// 两个输入框都在模型切换状态之后计算发送限制，最后一项是共享的额度原因。
const composerFixture = `function createRender(){
const e7=Array(200).fill(Symbol.for("react.memo_cache_sentinel"));
return function render(model,host,quotaReason,otherDisabled=false){
let nK=host,ty=otherDisabled,nG=false,nH=false,ok=false,nz=false,nN=false,nE=false,n1=false,oc=false,on=false,og=null;
let nQ=quotaReason,pending=false,extension=null;
const{activeMode:n8,modelSettings:n9}={activeMode:{settings:{model}},modelSettings:null};
let{agentMode:ov}={agentMode:"default"};
const submission={activeCollaborationMode:n8,agentMode:ov,resolvedHostId:nK,useAsbDirect:false};
let e2;
let rn=pending||extension?.pending,oF=ty&&"caller-disabled",rb=extension?.disabledReason,oW=nG&&"read-only-ssh-chat",oV=nH&&"provider-blocked",oK=ok&&"model-selection-unavailable",oG=nz&&"environment-busy",oH=nN&&nE&&"draft-tabs-restoring",oz=n1&&"policy-violation",oX=oc&&on&&"collaboration-mode-loading",oQ=og?.isLoading&&"service-tier-loading";e7[169]!==rb||e7[170]!==oF||e7[171]!==oW||e7[172]!==oV||e7[173]!==oK||e7[174]!==oG||e7[175]!==oH||e7[176]!==oz||e7[177]!==oX||e7[178]!==oQ||e7[179]!==nQ?(e2=[oF,rb,oW,oV,oK,oG,oH,oz,oX,oQ,nQ].filter(Boolean),e7[169]=rb,e7[170]=oF,e7[171]=oW,e7[172]=oV,e7[173]=oK,e7[174]=oG,e7[175]=oH,e7[176]=oz,e7[177]=oX,e7[178]=oQ,e7[179]=nQ,e7[180]=e2):e2=e7[180];let oJ=e2.join(",");
const view={submitDisabledReasons:oJ,onSubmitLocal:null};
return view.submitDisabledReasons;
};
}
// CodexComposerAdapter
`;

function harness(helper) {
  const failures = [];
  const context = vm.createContext({
    URL,
    __codeyQuotaUnlock: helper,
    __codeyPatchLog: (record) => failures.push(JSON.parse(record)),
    console: { error() {} },
  });
  vm.runInContext(patchSource, context);
  return {
    context,
    failures,
    patch: (source, assetUrl = url) => context.__codeyRendererPatchEntry(assetUrl, source) ?? source,
  };
}

test("only confirmed local third-party quota clears usage-limit and reserve-limit reasons", () => {
  const helper = { allowsLocalSend: ({ hostId, model }) => hostId === "local" && model === "third-party" };
  const h = harness(helper);
  const patched = h.patch(composerFixture);
  assert.equal(patched.split(marker).length - 1, 1);
  assert.equal(h.patch(patched), patched);
  assert.deepEqual(h.failures, []);

  vm.runInContext(patched, h.context);
  const render = h.context.createRender();
  assert.equal(h.context.__codeyComposerQuotaReady, undefined);
  assert.equal(render("gpt-official", "local", ""), "");
  assert.equal(h.context.__codeyComposerQuotaReady, true);
  assert.equal(render("third-party", "local", "usage-limit", false), "");
  assert.equal(render("third-party", "local", "reserve-limit", false), "");
  assert.equal(render("third-party", "local", "reserve-limit,usage-limit", false), "");
  assert.equal(render("third-party", "local", "usage-limit", true), "caller-disabled");
  assert.equal(render("gpt-official", "local", "usage-limit", false), "usage-limit");
  assert.equal(render("gpt-official", "local", "reserve-limit", false), "reserve-limit");
  assert.equal(render("gpt-official", "local", "reserve-limit,usage-limit", false), "reserve-limit,usage-limit");
  assert.equal(render("unknown", "local", "usage-limit", false), "usage-limit");
  assert.equal(render("third-party", "remote", "reserve-limit", false), "reserve-limit");
  assert.equal(render("gpt-official", "local", "", false), "");
  // React Compiler 缓存槽随模型切换自然失效，不复用上一次模型的放行判断。
  assert.equal(render("third-party", "local", "usage-limit", false), "");
  assert.equal(render("gpt-official", "local", "usage-limit", false), "usage-limit");
  helper.allowsLocalSend = () => false;
  assert.equal(render("third-party", "local", "usage-limit", false), "usage-limit");
});

test("missing, throwing, and non-boolean helpers preserve the official quota reasons", () => {
  for (const helper of [undefined, {}, { allowsLocalSend() { throw Error("unavailable"); } }, { allowsLocalSend: () => "true" }]) {
    const h = harness(helper);
    vm.runInContext(h.patch(composerFixture), h.context);
    const render = h.context.createRender();
    assert.equal(render("third-party", "local", "reserve-limit,usage-limit", false), "reserve-limit,usage-limit");
  }
});

test("renamed minified variables still match the semantic anchors exactly once", () => {
  const renamed = composerFixture
    .replace(/\bn8\b/g, "selectedMode")
    .replace(/\bnK\b/g, "resolvedHost")
    .replace(/\bnQ\b/g, "quotaReasons")
    .replace(/\boJ\b/g, "joinedReasons");
  const h = harness({ allowsLocalSend: ({ hostId, model }) => hostId === "local" && model === "third-party" });
  const patched = h.patch(renamed, "app://-/assets/async/914060.1e5b8f6646.js");
  assert.equal(patched.split(marker).length - 1, 1);
  assert.equal(h.patch(patched, "app://-/assets/async/914060.1e5b8f6646.js"), patched);
  vm.runInContext(patched, h.context);
  const render = h.context.createRender();
  assert.equal(render("third-party", "local", "usage-limit", false), "");
  assert.equal(render("gpt-official", "local", "usage-limit", false), "usage-limit");
  assert.deepEqual(h.failures, []);
});

test("duplicate or drifted quota gates are left unchanged and reported", () => {
  for (const [source, count] of [
    [composerFixture + composerFixture, 2],
    [composerFixture.replace("caller-disabled", "caller-other"), 0],
    [composerFixture.replace("extension?.disabledReason", "other?.disabledReason"), 0],
    [composerFixture.replace(".filter(Boolean)", ".map(Boolean)"), 0],
  ]) {
    const h = harness({ allowsLocalSend: () => true });
    assert.equal(h.patch(source), source);
    assert.equal(h.failures.length, 1);
    assert.equal(h.failures[0].operation, "renderer_patch:local third-party composer quota");
    assert.equal(h.failures[0].context.matchCount, count);
  }
});

test("unrelated assets and non-Codex code are untouched", () => {
  const h = harness();
  assert.equal(h.patch(composerFixture, "app://-/assets/chatgpt-composer.js"), composerFixture);
  assert.equal(h.patch(composerFixture, "https://example.com/assets/async/76344.88a5c21495.js"), composerFixture);
  const unrelated = composerFixture.replace("CodexComposerAdapter", "unrelated");
  assert.equal(h.patch(unrelated), unrelated);
  assert.equal(h.failures.length, 0);
});

test("numeric renderer URLs require a bounded hashed chunk name", () => {
  const accepted = harness({ allowsLocalSend: () => true });
  assert.notEqual(accepted.patch(composerFixture, "app://-/assets/async/634303.855e57c3e7.js?cache=1"), composerFixture);
  assert.notEqual(accepted.patch(composerFixture, "app://-/assets/async/0513.ABCDEF01.js"), composerFixture);
  assert.notEqual(accepted.patch(composerFixture, "app://-/assets/634303.855e57c3e7.js"), composerFixture);
  assert.notEqual(accepted.patch(composerFixture, `app://-/assets/async/1234567890.${"a".repeat(32)}.js`), composerFixture);

  for (const rejectedUrl of [
    "app://-/assets/app-primary-855e57c3e7.js",
    "app://-/assets/codex-composer-adapter-8f303ad0f240.js",
    "app://-/assets/async/composer.855e57c3e7.js",
    "app://-/assets/async/12345678901.855e57c3e7.js",
    "app://-/assets/async/634303.js",
    "app://-/assets/async/634303.abcdefg1.js",
    `app://-/assets/async/634303.${"a".repeat(33)}.js`,
    "app://-/assets/async/634303.855e57c3e7.cjs",
    "app://-/assets/async/634303.855e57c3e7.mjs",
    "app://-/assets/async/634303.not-a-hash.js",
    "app://-/assets/async/634303.855e57c3e7.js.map",
    "app://-/assets/634303.js",
    "app://-/webview/assets/async/634303.855e57c3e7.js",
    "app://-/assets/other/634303.855e57c3e7.js",
    "https://codex.example/assets/async/634303.855e57c3e7.js",
  ]) {
    const h = harness({ allowsLocalSend: () => true });
    assert.equal(h.patch(composerFixture, rejectedUrl), composerFixture);
  }
});

const usageBannerFixture = `function createUsageBannerModule(){
const memo=() => Array(40).fill(Symbol.for("react.memo_cache_sentinel"));
const warningId="codex.upsellBanner.enterprise.warning.title";
const hooks=[];
function useAuth(){hooks.push("auth");return{accountId:"acc-1",userId:"usr-1"}}
function useAtom(name){hooks.push(name);return{data:null}}
function useRef(init){hooks.push("ref");return{current:init}}
function B(e){
  let t,n,o,l=memo(),i={active:!0,hardBlocked:!0},s={account_id:"acc-1",rate_limit_upsell:{banner_type:"plus_rate_limit_reached",ctas:[{action:"reset_usage"}]}},c=!0,d=s?.rate_limit_upsell;
  t=d?.banner_type==="workspace_member_usage_limit_reached";
  let u=t;
  n=null!=s&&(!e||u||c)&&(i.active||i.hardBlocked||c||null!=s.rate_limit_upsell);
  let m=i.hardBlocked||c;
  return l[9]!==s||l[10]!==n||l[11]!==m?(o={canShowUsageBanners:n,imageGenerationLimit:null,onDismissImageGenerationLimit:null,rateLimit:s,sendBlocked:m},l[9]=s,l[10]=n,l[11]=m,l[12]=o):o=l[12],o;
}
function L(e,t){
  let n,s,c,d,u,m,p=memo(),{canShowUsageBanners:f,imageGenerationLimit:h,providerUsageNotice:q,rateLimit:g,selectedModel:y,sendBlocked:v}=e,_=e.hostId??"local",{accountId:S,userId:w}=useAuth(),A=useAtom("imgFailure"),E=useRef(null);
  n=null!=h&&null!=A?"img-key":void 0;
  let I=n;
  s={accountId:S,userId:w,selectedModel:y};
  let T=f&&null!=h;
  c={enabled:T};
  let{data:M}=useAtom(c.enabled?"imgQuery:on":"imgQuery:off"),D=null==h||v?g:M??g,R=D?.rate_limit_upsell,N=R?.banner_type==="image_generation_limit_reached",B2=useAtom("luna");
  d=f&&null!=g&&null!=e.rateLimitWarningThreshold?{type:"enterprise-warning",warningId}:e.lowerPriorityContent??null;
  let U=d;
  u=null!=D&&null!=R?{banner:R,fallbackContent:"unified"===t?null:U,hostId:_,mode:t,status:D,props:e}:null;
  let P=u;
  return m={backend:P,hostId:_,status:D,render:n=>!f||null==P||"legacy"!==t&&null==n?U:{type:"upsell-banner",banner:N?P.banner:n}},m;
}
return{yw:B,qs:L,hooks};
}`;

test("suppresses composer usage and upsell banners at the hCPT controller while preserving lowerPriorityContent and hooks", () => {
  const h = harness();
  const assetUrl = "app://-/assets/async/220329.ab050e1e0c.js";
  const patched = h.patch(usageBannerFixture, assetUrl);
  assert.ok(patched.includes("/*codey-composer-usage-banner-state*/"));
  assert.ok(patched.includes("/*codey-composer-usage-banner-skip*/"));
  assert.equal(h.patch(patched, assetUrl), patched);
  assert.deepEqual(h.failures, []);

  vm.runInContext(patched, h.context);
  const mod = h.context.createUsageBannerModule();
  const state = mod.yw(false);
  assert.equal(state.canShowUsageBanners, false);
  assert.equal(state.rateLimit, null);
  assert.equal(state.sendBlocked, true);

  const safetyFallback = { type: "safety-banner" };
  const legacy = mod.qs({
    canShowUsageBanners: true,
    imageGenerationLimit: { resetsAt: 9999999999 },
    rateLimit: {
      account_id: "acc-1",
      rate_limit_upsell: { title: "You’re out of Codex and Work usage" },
    },
    rateLimitWarningThreshold: 85,
    selectedModel: "[plus] gpt-6.2-astra",
    sendBlocked: true,
    lowerPriorityContent: safetyFallback,
  }, "legacy");
  assert.equal(legacy.backend, null);
  assert.equal(legacy.status, null);
  assert.equal(legacy.render({ type: "rendered-upsell" }), safetyFallback);
  assert.deepEqual([...mod.hooks], ["auth", "imgFailure", "ref", "imgQuery:off", "luna"]);

  const unified = mod.qs({
    canShowUsageBanners: true,
    imageGenerationLimit: null,
    rateLimit: {
      account_id: "acc-1",
      rate_limit_upsell: { title: "You’re out of Codex and Work usage" },
    },
    rateLimitWarningThreshold: 90,
    selectedModel: "[plus] gpt-6.2-astra",
    sendBlocked: true,
  }, "unified");
  assert.equal(unified.backend, null);
  assert.equal(unified.status, null);
  assert.equal(unified.render({ type: "rendered-upsell" }), null);

  // Reordered destructuring keys and optional rspack temp var declarations still match.
  const reordered = usageBannerFixture.replace(
    "let n,s,c,d,u,m,p=memo(),{canShowUsageBanners:f,imageGenerationLimit:h,providerUsageNotice:q,rateLimit:g,selectedModel:y,sendBlocked:v}=e,",
    "var tmp;let n,s,c,d,u,m,p=memo(),{selectedModel:y,providerUsageNotice:q,rateLimit:g,sendBlocked:v,imageGenerationLimit:h,canShowUsageBanners:f}=e,",
  );
  const reorderedPatched = h.patch(reordered, "app://-/assets/async/220330.ab050e1e0c.js");
  assert.ok(reorderedPatched.includes("/*codey-composer-usage-banner-skip*/f=!1,h=null,g=null;"));
  assert.deepEqual(h.failures, []);
});

test("pending model changes and extension blockers coexist with the current composer quota reason", () => {
  const padA = `/*${"a".repeat(5500)}*/`;
  const padB = `/*${"b".repeat(4200)}*/`;
  const composer = `function createRenderWithPendingChange(){
const tL=Array(240).fill(Symbol.for("react.memo_cache_sentinel"));
return function render(model,host,quotaReason,otherDisabled=false,extension){
let nd=host,tB=otherDisabled,nc=false,nm=quotaReason,pending=false;
const{activeMode:nx,modelSettings:nI}={activeMode:{settings:{model}},modelSettings:null};
let{agentMode:ov}={agentMode:"default"};
${padA}
const submission={activeCollaborationMode:nx,agentMode:ov,resolvedHostId:nd,useAsbDirect:false};
${padB}
let tw;
let rk=pending||extension?.pending,ru=tB&&"caller-disabled",rb=extension?.disabledReason,r_=nc&&"read-only-ssh-chat";tL[210]!==ru||tL[211]!==rb||tL[212]!==r_||tL[220]!==nm?(tw=[ru,rb,!1,r_,nm].filter(Boolean),tL[210]=ru,tL[211]=rb,tL[212]=r_,tL[220]=nm,tL[221]=tw):tw=tL[221];let rh=tw.join(",");
const view={modelChangePending:rk,submitDisabledReasons:rh,onSubmitLocal:null};
return view.submitDisabledReasons;
};
}
// CodexComposerAdapter
`;
  const helper = { allowsLocalSend: ({ hostId, model }) => hostId === "local" && model === "third-party" };
  const h = harness(helper);
  const patched = h.patch(composer, "app://-/assets/async/389536.20acb53619.js");
  assert.equal(patched.split(marker).length - 1, 1);
  assert.equal(h.patch(patched, "app://-/assets/async/389536.20acb53619.js"), patched);
  assert.deepEqual(h.failures, []);

  vm.runInContext(patched, h.context);
  const render = h.context.createRenderWithPendingChange();
  assert.equal(render("third-party", "local", "usage-limit", false, { pending: true, disabledReason: "extension-disabled" }), "extension-disabled");
  assert.equal(render("third-party", "local", "policy-violation"), "policy-violation");
  assert.equal(render("third-party", "local", "usage-limit", false), "");
  assert.equal(render("third-party", "local", "usage-limit", true), "caller-disabled");
  assert.equal(render("gpt-official", "local", "usage-limit", false), "usage-limit");
  assert.equal(render("third-party", "remote", "usage-limit", false), "usage-limit");
});
