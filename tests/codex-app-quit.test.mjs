import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const quitSource = readFileSync(new URL("../backend/src/cdp/app_quit.rs", import.meta.url), "utf8");
const quitScript = quitSource.match(/const APP_QUIT_SCRIPT: &str = r#"([\s\S]*?)"#;/)[1];

test("desktop quit invokes desktopApplication.quit once without relaunch and disposes RpcPromise", async () => {
  const calls = [];
  let acknowledged = false;
  let disposed = 0;
  const desktopApplication = {
    quit(options) {
      assert.equal(this, desktopApplication);
      calls.push(JSON.parse(JSON.stringify(options)));
      const pending = Promise.resolve().then(() => {
        acknowledged = true;
      });
      pending[Symbol.dispose] = () => {
        disposed += 1;
      };
      return pending;
    },
  };
  const context = vm.createContext({
    __codeyAppServices: { desktopApplication },
  });
  const disposeSymbol = vm.runInContext("Symbol.dispose", context);
  const quitOriginal = desktopApplication.quit;
  desktopApplication.quit = function wrappedQuit(options) {
    const pending = quitOriginal.call(this, options);
    pending[disposeSymbol] = () => {
      disposed += 1;
    };
    return pending;
  };
  const result = await vm.runInContext(quitScript, context);
  assert.equal(result, true);
  assert.equal(acknowledged, true);
  assert.equal(disposed, 1);
  assert.deepEqual(calls, [{ relaunch: false }]);
});

test("desktop quit reports an unavailable native service without closing windows", async () => {
  for (const __codeyAppServices of [undefined, {}, { desktopApplication: null }, { desktopApplication: {} }]) {
    const result = await vm.runInNewContext(quitScript, {
      __codeyAppServices,
      window: { close() { assert.fail("window.close must not replace app quit"); } },
    });
    assert.equal(result, false);
  }
});

test("desktop quit propagates a native RPC rejection without retrying and still disposes RpcPromise", async () => {
  let calls = 0;
  let disposed = 0;
  let disposeSymbol;
  const context = vm.createContext({
    __codeyAppServices: {
      desktopApplication: {
        quit() {
          calls += 1;
          const pending = Promise.reject(new Error("native quit unavailable"));
          pending[disposeSymbol] = () => {
            disposed += 1;
            throw new Error("dispose failure must not hide rejection");
          };
          return pending;
        },
      },
    },
  });
  disposeSymbol = vm.runInContext("Symbol.dispose", context);
  const result = vm.runInContext(quitScript, context);
  await assert.rejects(result, /native quit unavailable/);
  assert.equal(calls, 1);
  assert.equal(disposed, 1);
});
