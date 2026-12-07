import assert from "node:assert/strict";

import { flushHttpPullTransports } from "limesync/client";

import { getDiagnosticEvents } from "../diagnostics";
import {
  cloudZeroOriginConfigured,
  prepareCloudZeroConnection,
  registerPinnedCloudZeroResolver,
  reportCloudZeroMounted,
  subscribeCloudZeroResolver,
  waitForCloudZeroMounted,
  type PinnedCloudZeroTarget,
} from "./cloudZeroTarget";

// The successful install+decrypt path is covered end-to-end by cloud:prove
// (server/src/cloud/workerd-proof.ts). These cases lock the NEW security
// contract this seam adds: it must FAIL CLOSED — never operate the edge
// transport unless a pinned resolver hands it a target — so a hostile edge can
// never substitute a forged machine key onto an unpinned client.
//
// Plain node:assert style so it runs under `bun <file>` (the test:tooling chain).

const ORIGIN_ENV = "TM_CLOUD_ORIGIN";

function setEdgeOrigin(value: string | undefined) {
  registerPinnedCloudZeroResolver(undefined);
  if (value === undefined) delete process.env[ORIGIN_ENV];
  else process.env[ORIGIN_ENV] = value;
}

function recordedSince(mark: number, name: string) {
  return getDiagnosticEvents()
    .slice(mark)
    .some((event) => event.name === name);
}

function target(overrides: Partial<PinnedCloudZeroTarget> = {}): PinnedCloudZeroTarget {
  return {
    networkOrigin: "https://edge.example.com/testnet",
    auth: "phone-token",
    // status/store are only reached after normalize succeeds; these cases assert
    // the gating + failure branches, not a real install.
    status: { state: "active", recipient_device_id: "test-device", current_epoch: 1, network_id: "testnet" } as PinnedCloudZeroTarget["status"],
    store: {} as PinnedCloudZeroTarget["store"],
    ...overrides,
  };
}

// exercise the transport with a working key store.
function seededStore(network: string, epoch: number, key: Uint8Array): PinnedCloudZeroTarget["store"] {
  const content = [{ version: 1, networkID: network, epoch, key: key.slice(), installedAtMs: 0 }];
  return {
    async availability() {
      return { available: true as const, provider: "one-secure-store" as const };
    },
    async listDeviceKeys() {
      return [];
    },
    async saveDeviceKey() {},
    async removeDeviceKey() {},
    async listContentKeys(net: string) {
      return content.filter((entry) => entry.networkID === net).map((entry) => ({ ...entry, key: entry.key.slice() }));
    },
    async saveContentKey() {},
    async removeContentKey() {},
  } as PinnedCloudZeroTarget["store"];
}

// edge off: no origin flag -> null and the resolver is never consulted
{
  setEdgeOrigin(undefined);
  let consulted = 0;
  registerPinnedCloudZeroResolver(async () => {
    consulted += 1;
    return target();
  });
  assert.equal(cloudZeroOriginConfigured(), false);
  assert.equal(await prepareCloudZeroConnection(), null);
  assert.equal(consulted, 0);
}

// fail closed: origin configured but no pinned resolver -> null + diagnostic
{
  setEdgeOrigin("on");
  const mark = getDiagnosticEvents().length;
  assert.equal(cloudZeroOriginConfigured(), true);
  assert.equal(await prepareCloudZeroConnection(), null);
  assert.ok(recordedSince(mark, "cloud.zero.fail_closed"));
}

// unavailable: pinned resolver returns null (not enrolled) -> null + diagnostic
{
  setEdgeOrigin("on");
  let consulted = 0;
  registerPinnedCloudZeroResolver(async () => {
    consulted += 1;
    return null;
  });
  const mark = getDiagnosticEvents().length;
  assert.equal(await prepareCloudZeroConnection(), null);
  assert.equal(consulted, 1);
  assert.ok(recordedSince(mark, "cloud.zero.unavailable"));
}

// fail closed: pinned resolver throws -> null + diagnostic
{
  setEdgeOrigin("on");
  registerPinnedCloudZeroResolver(async () => {
    throw new Error("keychain locked");
  });
  const mark = getDiagnosticEvents().length;
  assert.equal(await prepareCloudZeroConnection(), null);
  assert.ok(recordedSince(mark, "cloud.zero.fail_closed"));
}

// fail closed: a target with an invalid origin refuses instead of half-installing
{
  setEdgeOrigin("on");
  registerPinnedCloudZeroResolver(async () => target({ networkOrigin: "not-a-url" }));
  const mark = getDiagnosticEvents().length;
  assert.equal(await prepareCloudZeroConnection(), null);
  assert.ok(recordedSince(mark, "cloud.zero.fail_closed"));
}

// fail closed: resolver revoked (unpair) while a resolution is in flight -> the
// now-stale target is discarded instead of reactivating the edge unpinned.
{
  setEdgeOrigin("on");
  let release: () => void = () => {};
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  registerPinnedCloudZeroResolver(async () => {
    await gate;
    return target({ networkOrigin: "https://edge.example.com/race", auth: "stale" });
  });
  const pending = prepareCloudZeroConnection();
  const mark = getDiagnosticEvents().length;
  registerPinnedCloudZeroResolver(undefined); // revoke mid-flight
  release();
  assert.equal(await pending, null);
  assert.ok(recordedSince(mark, "cloud.zero.fail_closed"));
}

// the resolver signal fires on registration, so a consumer can activate the edge
// the moment a pinned resolver lands (not only on the next unrelated config change).
{
  setEdgeOrigin("on");
  let notified = 0;
  const unsubscribe = subscribeCloudZeroResolver(() => {
    notified += 1;
  });
  registerPinnedCloudZeroResolver(async () => null);
  assert.equal(notified, 1);
  unsubscribe();
  setEdgeOrigin(undefined);
}

// generation ownership: cleanup from an older registration cannot clear the
// resolver that replaced it. React effect cleanup may run after a new owner has
// installed, so identity alone is not enough lifecycle protection.
{
  setEdgeOrigin("on");
  const unregisterOld = registerPinnedCloudZeroResolver(async () => null);
  let currentConsulted = 0;
  const unregisterCurrent = registerPinnedCloudZeroResolver(async () => {
    currentConsulted += 1;
    return null;
  });
  unregisterOld();
  assert.equal(await prepareCloudZeroConnection(), null);
  assert.equal(currentConsulted, 1, "stale cleanup preserves the current resolver");
  unregisterCurrent();
}

// BREAK-IT PROBE for the fail-closed claim: a bare revoke (unpair that does NOT
// change the connection config) must settle an active edge back to off. Teardown
// is async (final-state fail-closed, not instant), so a consumer mirroring
// zeroClient — re-deriving on the resolver signal — ENDS at null after the
// re-derive settles. This holds only because registerPinnedCloudZeroResolver
// notifies subscribers; without that notification the stale connection would
// survive the revoke indefinitely.
{
  setEdgeOrigin("on");
  let active: unknown = "EDGE_ACTIVE";
  let settle: () => void = () => {};
  const settled = new Promise<void>((resolve) => {
    settle = resolve;
  });
  const unsubscribe = subscribeCloudZeroResolver(() => {
    void prepareCloudZeroConnection().then((next) => {
      active = next;
      settle();
    });
  });
  registerPinnedCloudZeroResolver(undefined); // revoke, no config change
  await settled;
  assert.equal(active, null);
  unsubscribe();
  setEdgeOrigin(undefined);
}

// fail closed: an empty device bearer is refused even when the enrollment + key
// store are VALID (so install would otherwise succeed) — auth is validated at
// runtime, not just by type. Without the check this returns a ready connection
// with empty auth.
{
  const authNetwork = "authnet";
  setEdgeOrigin("on");
  registerPinnedCloudZeroResolver(async () => ({
    networkOrigin: `http://127.0.0.1:9948/${authNetwork}`,
    status: { state: "active", recipient_device_id: "test-device", current_epoch: 1, network_id: authNetwork } as PinnedCloudZeroTarget["status"],
    store: seededStore(authNetwork, 1, new Uint8Array(32).fill(7)),
    auth: "",
  }));
  const mark = getDiagnosticEvents().length;
  assert.equal(await prepareCloudZeroConnection(), null);
  assert.ok(recordedSince(mark, "cloud.zero.fail_closed"));
  flushHttpPullTransports();
  setEdgeOrigin(undefined);
}

// TOCTOU probe: networkOrigin is read EXACTLY ONCE, so a getter-backed target
// cannot hand a different origin to install than to the Zero client (which would
// connect to an origin with no codec). Without the snapshot this getter is read
// twice (normalize + install) and the two could diverge.
{
  const net = "toctouorigin";
  const origin = `http://127.0.0.1:9949/${net}`;
  let originReads = 0;
  setEdgeOrigin("on");
  registerPinnedCloudZeroResolver(async () => ({
    get networkOrigin() {
      originReads += 1;
      return origin;
    },
    auth: "phone-token",
    status: { state: "active", recipient_device_id: "test-device", current_epoch: 1, network_id: net } as PinnedCloudZeroTarget["status"],
    store: seededStore(net, 1, new Uint8Array(32).fill(9)),
  }));
  const conn = await prepareCloudZeroConnection();
  assert.equal(originReads, 1);
  assert.ok(conn && conn.origin === origin);
  assert.equal(conn.deviceID, "test-device");
  flushHttpPullTransports();
  setEdgeOrigin(undefined);
}

// TOCTOU probe: auth is snapshotted once, so a getter that later returns empty
// cannot produce a ready connection with empty auth. Without the snapshot the
// third read ('' on return) leaks through despite the earlier non-empty checks.
{
  const net = "toctouauth";
  const origin = `http://127.0.0.1:9950/${net}`;
  let authReads = 0;
  setEdgeOrigin("on");
  registerPinnedCloudZeroResolver(async () => ({
    networkOrigin: origin,
    get auth() {
      authReads += 1;
      return authReads >= 3 ? "" : "phone-token";
    },
    status: { state: "active", recipient_device_id: "test-device", current_epoch: 1, network_id: net } as PinnedCloudZeroTarget["status"],
    store: seededStore(net, 1, new Uint8Array(32).fill(5)),
  }));
  const conn = await prepareCloudZeroConnection();
  assert.ok(conn && conn.auth === "phone-token");
  flushHttpPullTransports();
  setEdgeOrigin(undefined);
}

// fleet commands cannot run until React has replaced the daemon Zero instance
// with the edge instance for this exact network.
{
  reportCloudZeroMounted(undefined);
  let resolved = false;
  const mounted = waitForCloudZeroMounted("mounted-net", 1_000).then(() => {
    resolved = true;
  });
  await Promise.resolve();
  assert.equal(resolved, false);
  reportCloudZeroMounted("other-net");
  await Promise.resolve();
  assert.equal(resolved, false);
  reportCloudZeroMounted("mounted-net");
  await mounted;
  assert.equal(resolved, true);
  await waitForCloudZeroMounted("mounted-net", 1);
  reportCloudZeroMounted(undefined);

  const controller = new AbortController();
  const cancelled = waitForCloudZeroMounted("cancelled-net", 1_000, controller.signal);
  controller.abort();
  await assert.rejects(cancelled, /cloud Zero mount was cancelled/);
  reportCloudZeroMounted("cancelled-net");
}

setEdgeOrigin(undefined);
console.log("cloudZeroTarget.test.ts: fail-closed resolver lifecycle verified");
