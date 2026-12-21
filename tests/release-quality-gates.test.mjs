import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";

const workflow = fs.readFileSync(
  new URL("../.github/workflows/build-desktop.yml", import.meta.url),
  "utf8",
);
const ciWorkflow = fs.readFileSync(
  new URL("../.github/workflows/ci.yml", import.meta.url),
  "utf8",
);
const macBuildScript = fs.readFileSync(
  new URL("../scripts/build.mjs", import.meta.url),
  "utf8",
);
const updateSource = fs.readFileSync(
  new URL("../backend/resources/install-codey-update.sh", import.meta.url),
  "utf8",
);
const windowsInstallerScript = fs.readFileSync(
  new URL("../scripts/installer/windows/Codey.nsi", import.meta.url),
  "utf8",
);

function assertRustQualityGates(job) {
  assert.match(job, /components: rustfmt, clippy/);
  assert.match(job, /cargo fmt --all -- --check/);
  assert.match(job, /cargo test --workspace --locked/);
  assert.match(job, /cargo clippy --workspace --all-targets --locked -- -D warnings/);
}

function workflowStep(from, to) {
  const fromIndex = workflow.indexOf(from);
  assert.notEqual(fromIndex, -1);
  const toIndex = workflow.indexOf(to, fromIndex);
  assert.notEqual(toIndex, -1);
  return workflow.slice(fromIndex, toIndex);
}

test("pull requests enforce the unified Rust quality gate", () => {
  assert.match(ciWorkflow, /^\s*RUSTFLAGS: -D warnings$/m);
  assertRustQualityGates(ciWorkflow);
  const windowsJob = ciWorkflow.slice(ciWorkflow.indexOf("\n  windows-rust:"));
  assert.match(windowsJob, /runs-on: windows-latest/);
  assert.match(windowsJob, /components: clippy/);
  assert.match(windowsJob, /cargo test --workspace --locked/);
  assert.match(
    windowsJob,
    /cargo clippy --workspace --all-targets --locked -- -D warnings/,
  );
});

function workflowJob(name, until) {
  return workflow.slice(
    workflow.indexOf(`\n  ${name}:`),
    workflow.indexOf(`\n  ${until}:`),
  );
}

test("tag-triggered desktop releases independently enforce Rust quality gates", () => {
  assert.match(workflow, /^\s*RUSTFLAGS: -D warnings$/m);
  const frontend = workflowJob("frontend", "frontend-check");
  const frontendCheck = workflowJob("frontend-check", "notes");
  const macosCheck = workflowJob("macos-check", "windows");
  const windowsCheck = workflowJob("windows-check", "publish");
  const publish = workflow.slice(workflow.indexOf("\n  publish:"));
  assertRustQualityGates(macosCheck);
  assert.match(frontendCheck, /pnpm run check/);
  assert.match(frontendCheck, /pnpm run test:js/);
  assert.match(frontendCheck, /needs: prepare\n/);
  assert.doesNotMatch(frontend, /pnpm run check|pnpm run test:js/);
  // 只有托管打包能命中 ci.yml 结论；标签发布不读取该输出，始终自带检查。
  assert.match(frontendCheck, /if: inputs.artifact_run_id == '' && needs.prepare.outputs.ci_passed != 'true'/);
  assert.match(windowsCheck, /if: inputs.artifact_run_id == '' && needs.prepare.outputs.ci_passed != 'true'/);
  assert.doesNotMatch(macosCheck, /ci_passed/);
  const prepare = workflowJob("prepare", "frontend");
  assert.match(prepare, /id: ci\s+if: inputs.build_id != ''\s+continue-on-error: true/);
  assert.match(prepare, /workflows\/ci.yml\/runs\?head_sha=\$\{RELEASE_SOURCE_SHA\}&event=push&status=success/);
  assert.match(publish, /- frontend-check/);
  assert.match(windowsCheck, /components: clippy/);
  assert.match(windowsCheck, /cargo test --workspace --locked/);
  assert.match(
    windowsCheck,
    /cargo clippy --workspace --all-targets --locked -- -D warnings/,
  );
  assert.match(publish, /- frontend/);
  assert.match(publish, /- macos-check/);
  assert.match(publish, /- windows-check/);
  assert.doesNotMatch(workflowJob("windows", "windows-check"), /cargo test --workspace/);
});

test("desktop release jobs reuse the prebuilt frontend overlay", () => {
  const frontend = workflowJob("frontend", "frontend-check");
  assert.match(frontend, /- name: Build embedded frontend assets\s+run: pnpm run vite:build/);
  assert.match(frontend, /name: frontend-overlay-assets\s+path: dist-overlay/);
  for (const job of [
    workflowJob("macos", "macos-check"),
    workflowJob("macos-check", "windows"),
    workflowJob("windows", "windows-check"),
    workflowJob("windows-check", "publish"),
  ]) {
    assert.match(job, /- name: Download prebuilt frontend overlay[\s\S]*?name: frontend-overlay-assets\s+path: dist-overlay/);
    assert.doesNotMatch(job, /pnpm run vite:build/);
    assert.match(job, /CODEY_SKIP_OVERLAY_BUILD: "1"/);
  }
  for (const job of [
    workflowJob("macos-check", "windows"),
    workflowJob("windows-check", "publish"),
  ]) {
    assert.match(job, /cargo test --workspace --locked\s+env:\s+CODEY_SKIP_OVERLAY_BUILD: "1"/);
    assert.match(job, /cargo clippy --workspace --all-targets --locked -- -D warnings\s+env:\s+CODEY_SKIP_OVERLAY_BUILD: "1"/);
  }
  assert.match(macBuildScript, /CODEY_SKIP_OVERLAY_BUILD/);
});

test("local releases run the same locked Rust checks", () => {
  const releaseScript = fs.readFileSync(new URL("../scripts/release.mjs", import.meta.url), "utf8");
  assert.match(releaseScript, /\["fmt", "--all", "--", "--check"\]/);
  assert.match(releaseScript, /\["test", "--workspace", "--locked"\]/);
  assert.match(releaseScript, /\["clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings"\]/);
  assert.match(releaseScript, /\["update", "--workspace"\]/);
  assert.doesNotMatch(releaseScript, /generate-lockfile/);
});

test("desktop builds generate embedded overlay assets before Cargo compiles", () => {
  const overlayBuild = macBuildScript.indexOf("build-overlay.mjs");
  const cargoBuild = macBuildScript.indexOf('"cargo"');
  assert.notEqual(overlayBuild, -1);
  assert.notEqual(cargoBuild, -1);
  assert.ok(
    overlayBuild < cargoBuild,
    "the ignored dist-overlay directory must be generated before include_str! is compiled",
  );
});

test("macOS updates retain a rollback bundle until the replacement launches", () => {
  const installer = fs.readFileSync(new URL("../backend/src/commands/updates.rs", import.meta.url), "utf8");
  assert.match(installer, /include_str!\("\.\.\/\.\.\/resources\/install-codey-update\.sh"\)/);
  const validated = updateSource.indexOf('test -x "$new_bundle/Contents/MacOS/codey"');
  const backup = updateSource.indexOf('/bin/mv "$app_bundle" "$backup_bundle"');
  const install = updateSource.indexOf('/bin/mv "$new_bundle" "$app_bundle"');
  const launch = updateSource.indexOf('/usr/bin/open -n "$app_bundle"');
  const confirmed = updateSource.indexOf("if codey_running; then", launch);
  const commit = updateSource.indexOf("replacement_committed=1");
  assert.ok(validated >= 0 && validated < backup && backup < install);
  assert.ok(install < launch && launch < confirmed && confirmed < commit);
  assert.match(
    updateSource,
    /if \[ "\$replacement_committed" -ne 1 \][\s\S]*?\/bin\/mv "\$backup_bundle" "\$app_bundle" \|\| exit 1/,
  );
  assert.doesNotMatch(updateSource, /rm -rf "\$app_bundle"\s*\n(?:\/bin\/)?mv "\$new_bundle"/);
});

test("macOS updater confirms the installed desktop and restores the original on failure", {
  skip: process.platform !== "darwin",
}, t => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "codey install "));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const app = path.join(root, "Codey 2.app");
  const payload = path.join(root, "Codey.app");
  const executable = "Contents/MacOS/codey";
  for (const [bundle, version] of [[app, "old"], [payload, "new"]]) {
    fs.mkdirSync(path.join(bundle, "Contents/MacOS"), { recursive: true });
    fs.writeFileSync(path.join(bundle, executable), version, { mode: 0o755 });
  }
  // 用可控的进程列表模拟系统复用了其他副本。解压、替换和回滚都运行实际脚本。
  const mocks = `
sleep() { :; }
mock_open() {
  test "$1" = -n && test "$2" = "$app_bundle" || exit 2
  echo request >> "$requests"
}
mock_ps() {
  echo "/other/Codey.app/Contents/MacOS/codey"
  echo "$app_bundle/Contents/MacOS/codey --codey-stdio-relay"
  if [ "$scenario" = retry ] && [ "$(wc -l < "$requests")" -ge 2 ]; then
    echo "$app_bundle/Contents/MacOS/codey"
  fi
}
`;
  const script = mocks + updateSource.replaceAll("/usr/bin/open", "mock_open").replaceAll("/bin/ps", "mock_ps");
  const requests = path.join(root, "requests");
  const tool = "Contents/MacOS/olem";
  const notices = "Contents/Resources/licenses/Olem";
  for (const scenario of ["unconfirmed", "missing-tool", "not-executable", "missing-notice", "empty-notice", "retry"]) {
    if (scenario !== "unconfirmed") {
      fs.writeFileSync(path.join(payload, "Contents/Info.plist"),
        '<plist version="1.0"><dict><key>CodeyOlemVersion</key><string>1.2.3</string></dict></plist>');
      fs.mkdirSync(path.join(payload, notices), { recursive: true });
      fs.writeFileSync(path.join(payload, notices, "LICENSE"), "license");
      fs.rmSync(path.join(payload, tool), { force: true });
      if (scenario !== "missing-tool") {
        fs.writeFileSync(path.join(payload, tool), "tool", { mode: scenario === "not-executable" ? 0o644 : 0o755 });
      }
      fs.rmSync(path.join(payload, notices, "THIRD_PARTY_NOTICES.md"), { force: true });
      if (scenario !== "missing-notice") {
        fs.writeFileSync(path.join(payload, notices, "THIRD_PARTY_NOTICES.md"), scenario === "empty-notice" ? "" : "notices");
      }
    }
    const archive = path.join(root, "update.zip");
    execFileSync("/usr/bin/ditto", ["-c", "-k", "--keepParent", payload, archive]);
    const bytes = fs.readFileSync(archive);
    const digest = createHash("sha256").update(bytes).digest("hex");
    fs.writeFileSync(requests, "");
    const result = spawnSync("/bin/sh", ["-c", script, "install-codey-update", "99999999", archive, app, String(bytes.length), digest], {
      env: { ...process.env, scenario, requests }, encoding: "utf8", timeout: 10000,
    });
    assert.ifError(result.error);
    const count = fs.readFileSync(requests, "utf8").split("\n").filter(Boolean).length;
    if (scenario === "unconfirmed") {
      assert.equal(result.status, 1, result.stderr);
      assert.match(result.stderr, /未检测到新版 Codey 桌面进程/);
      assert.ok(count > 1);
      assert.equal(fs.readFileSync(path.join(app, executable), "utf8"), "old");
    } else if (scenario !== "retry") {
      assert.equal(result.status, 1, result.stderr);
      assert.match(result.stderr, /检查内置 Olem/, scenario);
      assert.equal(count, 0);
      assert.equal(fs.readFileSync(path.join(app, executable), "utf8"), "old");
    } else {
      assert.equal(result.status, 0, result.stderr);
      assert.equal(count, 2);
      assert.equal(fs.readFileSync(path.join(app, executable), "utf8"), "new");
      assert.equal(fs.readFileSync(path.join(app, tool), "utf8"), "tool");
    }
    assert.deepEqual(fs.readdirSync(root).filter(name => name.startsWith(".codey-update")), []);
  }
});

test("desktop packages ship the pinned Olem executable and its matching notices", () => {
  for (const expected of ["README.md", "LICENSE", "THIRD_PARTY_NOTICES.md", "licenses/Olem/LICENSE", "licenses/Olem/THIRD_PARTY_NOTICES.md"]) {
    assert.ok(macBuildScript.includes(expected));
    assert.ok(workflow.includes(`Contents/Resources/${expected}`));
    assert.ok(windowsInstallerScript.includes(expected.replaceAll("/", "\\")));
  }
  assert.doesNotMatch(workflow, /vars\.CODEY_OLEM_/);
  assert.equal(workflow.match(/require\('\.\/scripts\/olem-release\.json'\)\.version/g)?.length, 2);
  assert.ok(workflow.includes("./target/release/olem.exe --version"));
  assert.match(workflow, /test -x "\$APP\/Contents\/MacOS\/olem"/);
  assert.match(macBuildScript, /chmodSync\(bundledOlemBinary, 0o755\)/);
  assert.ok(macBuildScript.includes("<key>CodeyOlemVersion</key>"));
  assert.ok(workflow.includes("Print :CodeyOlemVersion"));
  assert.ok(macBuildScript.indexOf("await prepareOlem(") < macBuildScript.indexOf('if (process.platform !== "darwin")'));
  assert.match(windowsInstallerScript, /File "\$\{PROJECT_ROOT\}\\target\\release\\olem\.exe"/);
  assert.match(windowsInstallerScript, /Rename "\$0\\previous-olem\.exe" "\$INSTDIR\\olem\.exe"/);
  assert.doesNotMatch(windowsInstallerScript, /taskkill|Stop-Process/i);
  assert.match(windowsInstallerScript, /Delete \/REBOOTOK "\$INSTDIR\\codey-fastctx\.exe"/);
  assert.match(windowsInstallerScript, /Delete \/REBOOTOK "\$INSTDIR\\olem\.exe"/);
});

test("Windows release publishes the installer without a portable zip", () => {
  const nsisInstallStep = workflowStep(
    "- name: Install NSIS",
    "- name: Download prebuilt frontend overlay",
  );
  const windowsPackageStep = workflowStep(
    "- name: Build Windows packages",
    "- name: Upload Windows installer",
  );

  assert.match(workflow, /name: codey-windows-x64-installer/);
  assert.match(workflow, /windows-x64-setup\.exe/);
  assert.match(nsisInstallStep, /nsis-\$version\.zip/);
  assert.match(nsisInstallStep, /nsis-\$version\/nsis-\$version\.zip/);
  assert.match(
    nsisInstallStep,
    /c7d27f780ddb6cffb4730138cd1591e841f4b7edb155856901cdf5f214394fa1/,
  );
  assert.match(nsisInstallStep, /curl\.exe -fL --retry 3 --retry-all-errors/);
  assert.match(nsisInstallStep, /NSIS archive hash mismatch/);
  assert.match(nsisInstallStep, /Join-Path \$nsisHome "Bin" "makensis\.exe"/);
  assert.match(nsisInstallStep, /MAKENSIS=/);
  assert.doesNotMatch(nsisInstallStep, /choco install nsis/);
  assert.match(
    windowsPackageStep,
    /New-Item -ItemType Directory -Force "dist\\windows" \| Out-Null/,
  );
  assert.ok(
    windowsPackageStep.indexOf('New-Item -ItemType Directory -Force "dist\\windows"') <
      windowsPackageStep.indexOf("& $makensis"),
  );
  assert.match(windowsPackageStep, /\$makensis = \$env:MAKENSIS/);
  assert.match(
    windowsPackageStep,
    /Get-Command makensis -ErrorAction SilentlyContinue/,
  );
  assert.doesNotMatch(windowsPackageStep, /\$makensis = "makensis"/);
});
