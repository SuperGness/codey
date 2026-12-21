import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

const buildScript = readFileSync(new URL("../scripts/build.mjs", import.meta.url), "utf8");
const installerScript = readFileSync(new URL("../scripts/installer/windows/Codey.nsi", import.meta.url), "utf8");
const workflow = readFileSync(new URL("../.github/workflows/build-desktop.yml", import.meta.url), "utf8");

test("desktop build script creates Codey packages without preparing or copying Olem", () => {
  assert.doesNotMatch(buildScript, /prepareOlem|CODEY_OLEM_VERSION|bundledOlem|licenses\/Olem/i);
  assert.match(buildScript, /copyFileSync\(binary, bundledBinary\)/);
  assert.doesNotMatch(buildScript, /CodeyOlemVersion|target\/release\/olem/);
});

test("new Windows installer contains Codey only and preserves managed legacy Olem cleanup", () => {
  assert.match(installerScript, /File "\/oname=Codey\.exe"/);
  assert.doesNotMatch(installerScript, /File .*olem\.exe|target\\release\\licenses\\Olem/);
  assert.match(installerScript, /IfFileExists "\$INSTDIR\\licenses\\Olem\\LICENSE"/);
  assert.match(installerScript, /IfFileExists "\$INSTDIR\\licenses\\Olem\\THIRD_PARTY_NOTICES\.md"/);
  assert.match(installerScript, /Delete \/REBOOTOK "\$INSTDIR\\olem\.exe"/);
});

test("release workflow inspects packaged artifacts for Olem files", () => {
  assert.match(workflow, /unzip -Z1 "\$ARCHIVE"[\s\S]*Olem files must not be present in the macOS release archive/);
  assert.match(workflow, /7z l -slt \$installer[\s\S]*Olem files must not be present in the Windows release installer/);
  assert.doesNotMatch(workflow, /CODEY_OLEM_VERSION|olem-release\.json|target\/release\/olem/);
});
