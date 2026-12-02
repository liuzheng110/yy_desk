import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { generateKeyPairSync, sign, createHash } from "node:crypto";
import { validateAppConfig } from "../check-app-config.mjs";
import { verifySignedPackage } from "../verify-release.mjs";
import { loadFrontend, newPinia } from "./frontend-loader.mjs";

const config = JSON.parse(readFileSync(new URL("../../src-tauri/tauri.conf.json", import.meta.url), "utf8"));
const cached = {
  cache_id: "cache-1",
  version: "0.2.0",
  portable_mode: false,
  release_url: "https://example.test/release",
  release_notes: "",
  downloaded_at: 1,
};
function updater(overrides = {}, eventOverrides = {}, options = {}) {
  newPinia();
  let checks = 0;
  let downloads = 0;
  const backend = {
    getDownloadedUpdate: async () => cached,
    checkForUpdates: async () => {
      checks++;
      return { update_available: true, latest_version: "0.2.0" };
    },
    downloadUpdate: async () => {
      downloads++;
      return cached;
    },
    installDownloadedUpdate: async () => {},
    cancelUpdateDownload: async () => {},
    ...overrides,
  };
  const mod = loadFrontend(
    "stores/updater.ts",
    {
      "@/lib/backend": { backend, UPDATE_DOWNLOAD_PROGRESS_EVENT: "progress" },
      "@/lib/identity": { APP_NAME: "TestApp", UPDATES_ENABLED: options.enabled ?? true },
      "@/lib/workGuard": { requestLeavePermission: options.requestLeavePermission ?? (async () => true) },
      "./app": { useAppStore: () => ({ version: "0.1.0", init: async () => {} }) },
      "@tauri-apps/api/event": { listen: async () => () => {}, ...eventOverrides },
    },
    options.globals ?? {},
  );
  return { store: mod.useUpdaterStore(), counts: () => ({ checks, downloads }) };
}

test("release refuses mismatched repository, version and tag", () => {
  assert.equal(validateAppConfig(config).productName, config.productName);
  assert.throws(() => validateAppConfig(config, { repository: "another/app" }), /repository/);
  assert.throws(() => validateAppConfig(config, { tag: "v99.0.0" }), /tag/);
  assert.throws(() => validateAppConfig(config, { version: "99.0.0" }), /version/);
});

test("release rejects invalid public key and non-HTTPS update source", () => {
  const copy = structuredClone(config);
  copy.plugins.updater.pubkey = "invalid";
  assert.throws(() => validateAppConfig(copy), /public key/);
  copy.plugins.updater.endpoints[0] = "http://example.test/latest.json";
  assert.throws(() => validateAppConfig(copy), /GitHub/);
});

test("signature verification rejects altered package, comment and wrong key", () => {
  // Ephemeral test key only; no production secret is read or stored.
  const { publicKey, privateKey } = generateKeyPairSync("ed25519");
  const keyId = Buffer.from("0102030405060708", "hex");
  const encodedKey = Buffer.from(
    `untrusted comment: minisign public key\n${Buffer.concat([Buffer.from("Ed"), keyId, publicKey.export({ format: "der", type: "spki" }).subarray(-32)]).toString("base64")}\n`,
  ).toString("base64");
  const bytes = Buffer.from("test installer");
  const signature = sign(null, createHash("blake2b512").update(bytes).digest(), privateKey);
  const comment = "timestamp:1";
  const lines = [
    "untrusted comment: test signature",
    Buffer.concat([Buffer.from("ED"), keyId, signature]).toString("base64"),
    `trusted comment: ${comment}`,
    sign(null, Buffer.concat([signature, Buffer.from(comment)]), privateKey).toString("base64"),
  ];
  const encoded = Buffer.from(lines.join("\n")).toString("base64");
  verifySignedPackage(bytes, encoded, encodedKey);
  assert.throws(() => verifySignedPackage(Buffer.from("tampered"), encoded, encodedKey), /verification/);
  const changed = [...lines];
  changed[2] += "tampered";
  assert.throws(
    () => verifySignedPackage(bytes, Buffer.from(changed.join("\n")).toString("base64"), encodedKey),
    /verification/,
  );
  assert.throws(() => verifySignedPackage(bytes, encoded, config.plugins.updater.pubkey), /mismatch/);
});

test("checking again preserves a downloaded package and does not redownload", async () => {
  const { store, counts } = updater();
  await store.start();
  assert.equal(store.state, "downloaded");
  await store.check(true);
  assert.equal(store.state, "downloaded");
  assert.equal(store.cached.cache_id, cached.cache_id);
  await store.onClick();
  assert.deepEqual(counts(), { checks: 0, downloads: 0 });
  store.stop();
});

test("failed installation with an evicted cache permits a fresh download", async () => {
  let reads = 0;
  const { store } = updater({
    getDownloadedUpdate: async () => (++reads === 1 ? cached : null),
    installDownloadedUpdate: async () => {
      throw new Error("cache corrupt");
    },
  });
  await store.start();
  await store.install();
  assert.equal(store.cached, null);
  assert.equal(store.state, "available");
  assert.equal(store.installing, false);
  store.stop();
});

test("duplicate install requests are ignored", async () => {
  let finish;
  let calls = 0;
  const { store } = updater({
    installDownloadedUpdate: () => {
      calls++;
      return new Promise((resolve) => {
        finish = resolve;
      });
    },
  });
  await store.start();
  const pending = store.install();
  await store.install();
  await store.check(true);
  assert.equal(calls, 1);
  assert.equal(store.state, "downloaded");
  finish();
  await pending;
  store.stop();
});

test("stopping during listener setup removes the late listener", async () => {
  let attach;
  let removed = 0;
  let signal;
  const listening = new Promise((resolve) => {
    signal = resolve;
  });
  const { store } = updater(
    {},
    {
      listen: () =>
        new Promise((resolve) => {
          attach = resolve;
          signal();
        }),
    },
  );
  const pending = store.start();
  await listening;
  store.stop();
  attach(() => {
    removed++;
  });
  await pending;
  assert.equal(removed, 1);
  assert.equal(store.initializing, false);
});

test("startup is not marked ready when the backend handshake fails", async () => {
  const mod = loadFrontend("lib/startup.ts", {
    "./workGuard": { requestLeavePermission: async () => true },
    "./toast": { toastError() {} },
    "./backend": {
      backend: {
        markFrontendReady: async () => {
          throw new Error("not ready");
        },
      },
    },
    "@tauri-apps/api/event": { listen: async () => () => {} },
  });
  await assert.rejects(mod.markFrontendReady(), /not ready/);
  assert.equal(mod.isFrontendReady(), false);
});

test("partial startup subscription is rolled back", async () => {
  let calls = 0;
  let removed = 0;
  const mod = loadFrontend("lib/startup.ts", {
    "./workGuard": { requestLeavePermission: async () => true },
    "./toast": { toastError() {} },
    "./backend": { backend: {} },
    "@tauri-apps/api/event": {
      listen: async () => {
        if (++calls === 2) throw new Error("listen failed");
        return () => {
          removed++;
        };
      },
    },
  });
  await assert.rejects(mod.connectStartupEvents(), /listen failed/);
  assert.equal(removed, 1);
});

test("unconfigured updater never restores cache, checks or downloads", async () => {
  let restores = 0;
  const { store, counts } = updater(
    {
      getDownloadedUpdate: async () => {
        restores++;
        return cached;
      },
    },
    {},
    { enabled: false },
  );
  await store.start();
  await store.check(true);
  await store.download();
  assert.equal(restores, 0);
  assert.deepEqual(counts(), { checks: 0, downloads: 0 });
  assert.match(store.notice.text, /尚未配置/);
});

test("cancelling work protection preserves downloaded update without installing", async () => {
  let installs = 0;
  const { store } = updater(
    {
      installDownloadedUpdate: async () => {
        installs++;
      },
    },
    {},
    { requestLeavePermission: async () => false },
  );
  await store.start();
  await store.install();
  assert.equal(installs, 0);
  assert.equal(store.state, "downloaded");
  assert.equal(store.installing, false);
  store.stop();
});

test("unconfigured publication is rejected even when normal development is allowed", () => {
  assert.doesNotThrow(() => validateAppConfig(config, { updatesEnabled: false }));
  assert.throws(() => validateAppConfig(config, { updatesEnabled: false, release: true }), /Configure|Enable/);
  const configured = structuredClone(config);
  configured.plugins.updater.endpoints = ["https://github.com/example/studio/releases/latest/download/latest.json"];
  assert.throws(() => validateAppConfig(configured, { updatesEnabled: false, release: true }), /Enable/);
  assert.doesNotThrow(() =>
    validateAppConfig(configured, {
      updatesEnabled: true,
      release: true,
      repository: "example/studio",
      tag: `v${config.version}`,
    }),
  );
});

test("work protection cancels, unregisters, and never permits competing quit/update actions", async () => {
  const mod = loadFrontend("lib/workGuard.ts");
  const unregister = mod.registerWorkGuard(() => "Unsaved project");
  const pending = mod.requestLeavePermission("quit");
  assert.equal(mod.leaveDialog.open, true);
  assert.equal(await mod.requestLeavePermission("update"), false);
  mod.resolveLeavePermission(false);
  assert.equal(await pending, false);
  const next = mod.requestLeavePermission("update");
  mod.resolveLeavePermission(true);
  assert.equal(await next, true);
  unregister();
  assert.equal(await mod.requestLeavePermission("quit"), true);
});

test("broken work-state provider fails closed", async () => {
  const mod = loadFrontend("lib/workGuard.ts");
  mod.registerWorkGuard(() => {
    throw new Error("failed");
  });
  await assert.rejects(mod.requestLeavePermission("quit"), /无法确认/);
});

function fakeClock() {
  let sequence = 0;
  const timers = new Map();
  return {
    timers,
    globals: {
      window: {
        __TAURI_INTERNALS__: {},
        setTimeout: (callback, delay) => {
          const id = ++sequence;
          timers.set(id, { callback, delay });
          return id;
        },
        clearTimeout: (id) => timers.delete(id),
      },
    },
    async tick() {
      const [id, timer] = timers.entries().next().value;
      timers.delete(id);
      await timer.callback();
    },
  };
}

test("startup checks after 3 seconds, downloads automatically and waits for a click to install", async () => {
  const clock = fakeClock();
  let installs = 0;
  const { store, counts } = updater(
    {
      getDownloadedUpdate: async () => null,
      installDownloadedUpdate: async () => {
        installs++;
      },
    },
    {},
    clock,
  );
  await store.start();
  assert.equal(clock.timers.values().next().value.delay, 3000);
  await clock.tick();
  assert.deepEqual(counts(), { checks: 1, downloads: 1 });
  assert.equal(store.state, "downloaded");
  assert.equal(installs, 0);
  assert.equal(clock.timers.values().next().value.delay, 30 * 60 * 1000);
  await clock.tick();
  assert.deepEqual(counts(), { checks: 1, downloads: 1 });
  assert.equal(installs, 0);
  await store.onClick();
  assert.equal(installs, 1);
  store.stop();
  assert.equal(clock.timers.size, 0);
});

test("periodic checking continues when no new version is available", async () => {
  const clock = fakeClock();
  let checks = 0;
  const { store } = updater(
    {
      getDownloadedUpdate: async () => null,
      checkForUpdates: async () => {
        checks++;
        return { update_available: false };
      },
    },
    {},
    clock,
  );
  await store.start();
  await clock.tick();
  assert.equal(store.state, "none");
  assert.equal(clock.timers.values().next().value.delay, 30 * 60 * 1000);
  await clock.tick();
  assert.equal(checks, 2);
  store.stop();
});

test("failed automatic download retries later without installing or displaying ready state", async () => {
  const clock = fakeClock();
  let downloads = 0;
  let installs = 0;
  const { store } = updater(
    {
      getDownloadedUpdate: async () => null,
      downloadUpdate: async () => {
        if (++downloads === 1) throw new Error("offline");
        return cached;
      },
      installDownloadedUpdate: async () => {
        installs++;
      },
    },
    {},
    clock,
  );
  await store.start();
  await clock.tick();
  assert.equal(store.state, "available");
  assert.equal(store.cached, null);
  assert.match(store.error, /offline/);
  assert.equal(clock.timers.values().next().value.delay, 5 * 60 * 1000);
  await clock.tick();
  assert.equal(store.state, "downloaded");
  assert.equal(installs, 0);
  store.stop();
});

test("download progress is attempt-scoped and unknown totals stay indeterminate", async () => {
  let entered;
  const downloading = new Promise((resolve) => {
    entered = resolve;
  });
  let emit;
  let finish;
  let attempt;
  const { store } = updater(
    {
      getDownloadedUpdate: async () => null,
      downloadUpdate: (_version, id) => {
        attempt = id;
        entered();
        return new Promise((resolve) => {
          finish = resolve;
        });
      },
    },
    {
      listen: async (_event, callback) => {
        emit = callback;
        return () => {};
      },
    },
  );
  await store.start();
  const pending = store.check();
  await downloading;
  assert.equal(store.state, "downloading");
  emit({ payload: { attempt_id: "another-attempt", version: "0.2.0", downloaded: 99, total: 100 } });
  assert.equal(store.progress.downloaded, 0);
  emit({ payload: { attempt_id: attempt, version: "0.2.0", downloaded: 25, total: null } });
  assert.equal(store.progressPercent, null);
  emit({ payload: { attempt_id: attempt, version: "0.2.0", downloaded: 25, total: 100 } });
  assert.equal(store.progressPercent, 25);
  await store.check();
  finish(cached);
  await pending;
  assert.equal(store.state, "downloaded");
  store.stop();
});

test("stopping during a check discards stale results and cannot start a download or another timer", async () => {
  const clock = fakeClock();
  let finish;
  const { store, counts } = updater(
    {
      getDownloadedUpdate: async () => null,
      checkForUpdates: () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    },
    {},
    clock,
  );
  await store.start();
  const pending = clock.tick();
  store.stop();
  finish({ update_available: true, latest_version: "0.2.0" });
  await pending;
  assert.equal(counts().downloads, 0);
  assert.equal(store.state, "idle");
  assert.equal(clock.timers.size, 0);
});

test("stopping a download cancels transport and ignores late completion", async () => {
  let entered;
  const downloading = new Promise((resolve) => {
    entered = resolve;
  });
  let finish;
  let cancelled = 0;
  const { store } = updater({
    getDownloadedUpdate: async () => null,
    downloadUpdate: () =>
      new Promise((resolve) => {
        finish = resolve;
        entered();
      }),
    cancelUpdateDownload: async () => {
      cancelled++;
    },
  });
  await store.start();
  const pending = store.check();
  await downloading;
  store.stop();
  finish(cached);
  await pending;
  assert.equal(cancelled, 1);
  assert.equal(store.cached, null);
  assert.equal(store.state, "idle");
});

test("manual-only updates are never automatically downloaded", async () => {
  const { store, counts } = updater({
    getDownloadedUpdate: async () => null,
    checkForUpdates: async () => ({ update_available: true, manual_update_only: true, latest_version: "0.2.0" }),
  });
  await store.start();
  await store.check();
  await store.onClick();
  assert.equal(counts().downloads, 0);
  assert.match(store.title(), /手动安装/);
  store.stop();
});

test("repeated window and tray quit requests use one decision and keep work on cancel", async () => {
  const handlers = new Map();
  const actions = [];
  let desktopSettings = { closeActionPrompted: false, quitOnClose: false, iconTheme: "black" };
  let saves = 0;
  let decide;
  let checks = 0;
  const mod = loadFrontend("lib/startup.ts", {
    "./workGuard": {
      requestLeavePermission: () => {
        checks++;
        return new Promise((resolve) => {
          decide = resolve;
        });
      },
    },
    "./toast": { toastError() {} },
    "./backend": {
      backend: {
        completeAppClose: async (action) => actions.push(action),
        loadDesktopSettings: async () => ({ ...desktopSettings }),
        saveDesktopSettings: async (settings) => {
          desktopSettings = { ...settings };
          saves++;
        },
      },
    },
    "@tauri-apps/api/event": {
      listen: async (name, fn) => {
        handlers.set(name, fn);
        return () => handlers.delete(name);
      },
    },
  });
  const disconnect = await mod.connectStartupEvents();
  const close = handlers.get(mod.APP_CLOSE_REQUESTED_EVENT);
  const first = close({ payload: "settings" });
  await close({ payload: "quit" });
  await new Promise(setImmediate);
  assert.equal(mod.choosingCloseAction.value, true);
  assert.equal(checks, 0);
  mod.finishCloseChoice("cancel", true);
  await first;
  assert.deepEqual(actions, []);

  const hide = close({ payload: "settings" });
  await new Promise(setImmediate);
  mod.finishCloseChoice("hide", true);
  await hide;
  assert.deepEqual(actions, ["hide"]);
  assert.equal(checks, 0);

  assert.deepEqual(desktopSettings, { closeActionPrompted: true, quitOnClose: false, iconTheme: "black" });
  assert.equal(saves, 1);
  await close({ payload: "settings" });
  assert.deepEqual(actions, ["hide", "hide"]);
  await mod.saveClosePreference("ask");
  const windowQuit = close({ payload: "settings" });
  await new Promise(setImmediate);
  mod.finishCloseChoice("quit", true);
  await new Promise(setImmediate);
  assert.equal(checks, 1);
  decide(false);
  await windowQuit;
  assert.equal(desktopSettings.closeActionPrompted, false);
  assert.deepEqual(actions, ["hide", "hide"]);
  const trayQuit = close({ payload: "quit" });
  assert.equal(mod.choosingCloseAction.value, false);
  decide(true);
  await trayQuit;
  assert.deepEqual(actions, ["hide", "hide", "quit"]);
  await mod.saveClosePreference("quit");
  const rememberedQuit = close({ payload: "settings" });
  await new Promise(setImmediate);
  assert.equal(mod.choosingCloseAction.value, false);
  decide(true);
  await rememberedQuit;
  assert.deepEqual(actions, ["hide", "hide", "quit", "quit"]);
  disconnect();
  assert.equal(handlers.size, 0);
});
