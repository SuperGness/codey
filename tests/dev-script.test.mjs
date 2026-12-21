import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { pinnedOlemAsset, supportsBundledOlem } from "../scripts/olem.mjs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";
import {
  cargoProfile,
  codeyExecutablePaths,
  developmentEnvironment,
  ensureUnlockedCodeyOnWindows,
  forceKillEnabled,
} from "../scripts/dev.mjs";

test("development rejects incomplete Olem pins instead of silently using an old executable", async (t) => {
  const root = mkdtempSync(join(tmpdir(), "codey-dev-"));
  t.after(() => rmSync(root, { force: true, recursive: true }));
  for (const env of [{ CODEY_OLEM_VERSION: "1.2.3" }, { CODEY_OLEM_SHA256: "ab".repeat(32) }]) {
    await assert.rejects(developmentEnvironment({ root, args: [], env }), /CODEY_OLEM_SHA256|内置发布包/);
  }
});

test("development fetches the pinned archive before executing any previous binary", {
  skip: !supportsBundledOlem(),
}, async (t) => {
  const root = mkdtempSync(join(tmpdir(), "Codey 开发 ' "));
  t.after(() => rmSync(root, { force: true, recursive: true }));
  const env = { CARGO_TARGET_DIR: "构建 目录", PATH: root };
  const output = join(root, env.CARGO_TARGET_DIR, "debug");
  mkdirSync(output, { recursive: true });
  const binary = join(output, process.platform === "win32" ? "olem.exe" : "olem");
  const old = "#!/bin/sh\necho 'olem 0.1.12'\n";
  writeFileSync(binary, old, { mode: 0o755 });
  const fetch = t.mock.method(globalThis, "fetch", async () => new Response("broken package"));
  const args = ["--profile=dev", "--", "--release"];
  await assert.rejects(developmentEnvironment({ root, args, env }), /SHA-256/);
  assert.equal(fetch.mock.calls[0].arguments[0], pinnedOlemAsset().url);
  assert.equal(readFileSync(binary, "utf8"), old);
  assert.equal(env.CODEY_OLEM_VERSION, undefined);
});

test("development does not install a host binary for an unrelated target", async (t) => {
  const root = mkdtempSync(join(tmpdir(), "codey-dev-"));
  t.after(() => rmSync(root, { force: true, recursive: true }));
  const fetch = t.mock.method(globalThis, "fetch", assert.fail);
  assert.deepEqual(await developmentEnvironment({ root, args: ["--target=foreign-os"], env: {} }), {});
  assert.equal(fetch.mock.callCount(), 0);
  assert.equal(existsSync(join(root, "target")), false);
});

test("dev script derives the exact Cargo output executable", () => {
  const root = "/workspace/codey";
  const env = {};

  assert.equal(cargoProfile([]), "debug");
  assert.equal(cargoProfile(["--release"]), "release");
  assert.equal(cargoProfile(["--", "--release"]), "debug");
  assert.equal(cargoProfile(["--profile", "bench"]), "bench");
  assert.equal(cargoProfile(["--profile=custom"]), "custom");
  assert.deepEqual(codeyExecutablePaths({ root, args: [], env }), [
    join(root, "target", "debug", "codey.exe").toLowerCase(),
  ]);
  assert.deepEqual(
    codeyExecutablePaths({ root, args: ["--release"], env }),
    [join(root, "target", "release", "codey.exe").toLowerCase()],
  );
  assert.deepEqual(
    codeyExecutablePaths({ root, args: ["--target", "x86_64-pc-windows-msvc"], env }),
    [join(root, "target", "x86_64-pc-windows-msvc", "debug", "codey.exe").toLowerCase()],
  );
  assert.deepEqual(
    codeyExecutablePaths({ root, args: ["--profile=dev", "--target-dir", "custom", "--", "--target", "ignored"], env }),
    [resolve(root, "custom", "debug", "codey.exe").toLowerCase()],
  );
  assert.deepEqual(codeyExecutablePaths({ root, args: ["--target=.."], env }), []);
  assert.deepEqual(codeyExecutablePaths({ root, args: ["--profile", "../other"], env }), []);
});

test("force termination requires an explicit opt-in", () => {
  assert.equal(forceKillEnabled({}), false);
  assert.equal(forceKillEnabled({ CODEY_DEV_FORCE_KILL: "true" }), false);
  assert.equal(forceKillEnabled({ CODEY_DEV_FORCE_KILL: "1" }), true);
});

test("Windows dev start stops before Cargo unless force termination is requested", () => {
  const messages = [];
  const log = {
    error: (message) => messages.push(message),
    log: () => assert.fail("should not report a forced termination"),
    warn: () => assert.fail("should inspect the matching process successfully"),
  };
  const calls = [];
  const spawn = (...args) => {
    calls.push(args);
    return { status: 0, stdout: "412\r\n" };
  };

  const proceed = ensureUnlockedCodeyOnWindows({
    args: [],
    env: {},
    log,
    platform: "win32",
    root: "/workspace/codey",
    spawn,
  });

  assert.equal(proceed, false);
  assert.equal(calls.length, 1);
  assert.match(calls[0][1][3], /^\$paths = @\(.+\); Get-CimInstance/);
  assert.match(messages[0], /CODEY_DEV_FORCE_KILL=1/);
});

test("Windows dev start verifies a forced termination before continuing", () => {
  const messages = [];
  const responses = [
    { status: 0, stdout: "412\n" },
    { status: 0, stdout: "412\n" },
    { status: 0, stdout: "" },
  ];
  const calls = [];
  const proceed = ensureUnlockedCodeyOnWindows({
    args: [],
    env: { CODEY_DEV_FORCE_KILL: "1" },
    log: {
      error: (message) => messages.push(message),
      log: (message) => messages.push(message),
      warn: (message) => messages.push(message),
    },
    platform: "win32",
    root: "/workspace/codey",
    spawn: (...args) => {
      calls.push(args);
      return responses.shift();
    },
  });

  assert.equal(proceed, true);
  assert.equal(responses.length, 0);
  assert.match(calls[1][1][3], /Where-Object .+ \| ForEach-Object/s);
  assert.deepEqual(messages, ["[dev] 已强制结束本地 Codey 进程：412"]);
});

test("Windows dev start does not continue when a forced termination fails", () => {
  const messages = [];
  const responses = [
    { status: 0, stdout: "412\n" },
    { status: 1, stderr: "access denied" },
  ];
  const proceed = ensureUnlockedCodeyOnWindows({
    args: [],
    env: { CODEY_DEV_FORCE_KILL: "1" },
    log: {
      error: (message) => messages.push(message),
      log: () => assert.fail("should not report a forced termination"),
      warn: () => assert.fail("should not downgrade a termination failure"),
    },
    platform: "win32",
    root: "/workspace/codey",
    spawn: () => responses.shift(),
  });

  assert.equal(proceed, false);
  assert.equal(responses.length, 0);
  assert.match(messages[0], /access denied/);
});
