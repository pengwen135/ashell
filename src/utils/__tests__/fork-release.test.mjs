import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { stripTypeScriptTypes } from "node:module";
import { test } from "node:test";
import * as release from "../forkRelease.ts";

const repo = "https://github.com/pengwen135/ashell";
const asset = { url: repo + "/releases/download/v2.0.0/app.exe", signature: "fixture" };
const missing = "Could not fetch a valid release JSON from the remote";

test("only the fork's release assets are candidates, including static manifests", () => {
  assert.equal(release.FORK_URL, repo);
  assert.ok(release.hasForkAssets(asset));
  assert.ok(release.hasForkAssets({ platforms: { "windows-x86_64": asset } }));
  for (const url of [
    repo + "-other/releases/download/v2/app.exe",
    repo + "/../../other/project/releases/download/v2/app.exe",
    "https://github.com/other/project/releases/download/v2/app.exe",
    "http://github.com/pengwen135/ashell/releases/download/v2/app.exe",
  ]) {
    assert.equal(release.isForkLink(url), false);
    assert.equal(release.hasForkAssets({ platforms: { a: asset, b: { ...asset, url } } }), false);
  }
  for (const data of [null, {}, { platforms: {} }, { ...asset, signature: " " }, { ...asset, url: repo }]) {
    assert.equal(release.hasForkAssets(data), false);
  }
});

test("only the exact CLI absence code gets the version-specific hint", () => {
  assert.ok(release.isCliUnavailable("CLI_RELEASE_UNAVAILABLE"));
  assert.ok(release.isCliUnavailable(new Error("CLI_RELEASE_UNAVAILABLE")));
  for (const error of ["HTTP 403", "HTTP 500", "timeout", "CLI_RELEASE_UNAVAILABLE: unrelated"]) {
    assert.equal(release.isCliUnavailable(error), false);
  }
});

const source = readFileSync(new URL("../../composables/useUpdater.ts", import.meta.url), "utf8")
  .replace(/^import .*$/gm, "").replace(/^export /gm, "");
function updater(check, isTauri = true) {
  const bindings = {
    ...release, check, isTauri, ref: value => ({ value }),
    relaunch: assert.fail,
  };
  return new Function(...Object.keys(bindings), stripTypeScriptTypes(source) + "\nreturn useUpdater()")(
    ...Object.values(bindings),
  );
}

test("missing manifests never mean current, startup suppresses transport errors", async () => {
  assert.equal(await updater(assert.fail, false).checkForUpdates(), "skipped");
  assert.equal(await updater(async () => null).checkForUpdates(), "current");
  for (const error of [missing, new Error("missing field `signature`"), "the `signature` field was not set on the updater response"]) {
    const ui = updater(async () => { throw error; });
    assert.equal(await ui.checkForUpdates({ silent: true }), "unavailable");
    assert.equal(await ui.checkForUpdates(), "unavailable");
    assert.equal(ui.updateState.value, "idle");
  }
  const ui = updater(async () => { throw Error("timeout"); });
  assert.equal(await ui.checkForUpdates({ silent: true }), "skipped");
  await assert.rejects(ui.checkForUpdates(), /timeout/);
});

test("only explicit install invokes native verification, recheck discards stale offers", async () => {
  let installs = 0, closed = 0;
  const candidate = {
    rawJson: asset, version: "2.0.0", body: "notes",
    async close() { closed++; },
    async downloadAndInstall() { installs++; throw Error("invalid signature"); },
  };
  const offers = [candidate, { ...candidate, rawJson: { ...asset, url: "https://example.org/app.exe" } }];
  const ui = updater(async () => offers.shift());
  const startup = ui.checkForUpdates({ silent: true });
  assert.equal(await ui.checkForUpdates(), "skipped");
  assert.equal(await startup, "available");
  assert.equal(installs, 0);
  await assert.rejects(ui.downloadAndInstall(), /invalid signature/);
  assert.equal(ui.updateState.value, "available");
  assert.equal(await ui.checkForUpdates(), "unavailable");
  assert.equal(ui.newVersion.value, "");
  assert.equal(ui.releaseBody.value, "");
  assert.equal(closed, 2);
  await ui.downloadAndInstall();
  assert.equal(installs, 1);
});
