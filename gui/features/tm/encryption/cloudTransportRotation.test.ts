import assert from "node:assert/strict";

import { flushHttpPullTransports } from "limesync/client";

import { installTeamMachineCloudPayloadTransport } from "./cloudTransport";
import type {
  DeviceKeyMaterialV1,
  DeviceKeyStore,
  StoredContentKeyV1,
} from "./deviceKeyStoreContract";
import type { EncryptionEnrollmentStatusV1 } from "./protocol";

// Regression for the epoch-rotation stale-keyring bug. orez ensureHttpPullTransport
// keeps the FIRST transport per origin when codec IDs match (stable across epochs);
// a per-call snapshot keyring would be discarded on the second install and the kept
// codec would stay frozen at epoch 1. installTeamMachineCloudPayloadTransport now holds
// one persistent keyring+codec per origin and re-hydrates it in place, so a rotated
// epoch takes on the kept codec. End-to-end encrypt/decrypt across epochs is covered
// by cloud:prove; this locks the persistence + epoch lifecycle it depends on.
//
// Plain node:assert style so it runs under `bun <file>` (the test:tooling chain).

const networkID = "testnet";
const origin = `http://127.0.0.1:9944/${networkID}`;
const epoch1Key = new Uint8Array(32).fill(11);
const epoch2Key = new Uint8Array(32).fill(22);

function activeStatus(epoch: number): EncryptionEnrollmentStatusV1 {
  // installTeamMachineCloudPayloadTransport reads only state/current_epoch/network_id.
  return { state: "active", current_epoch: epoch, network_id: networkID } as EncryptionEnrollmentStatusV1;
}

function memoryStore(keys: readonly StoredContentKeyV1[]): DeviceKeyStore {
  const content = keys.map((key) => ({ ...key, key: key.key.slice() }));
  const devices: DeviceKeyMaterialV1[] = [];
  return {
    async availability() {
      return { available: true as const, provider: "one-secure-store" as const };
    },
    async listDeviceKeys() {
      return devices;
    },
    async saveDeviceKey() {},
    async removeDeviceKey() {},
    async listContentKeys(network) {
      return content.filter((entry) => entry.networkID === network);
    },
    async saveContentKey() {},
    async removeContentKey() {},
  };
}

function storedKeyFor(network: string, epoch: number, key: Uint8Array): StoredContentKeyV1 {
  return { version: 1, networkID: network, epoch, key, installedAtMs: 0 };
}

function storedKey(epoch: number, key: Uint8Array): StoredContentKeyV1 {
  return storedKeyFor(networkID, epoch, key);
}

// The device holds both epochs locally (rotation keeps prior epochs for history).
const store = memoryStore([storedKey(1, epoch1Key), storedKey(2, epoch2Key)]);

try {
  const first = await installTeamMachineCloudPayloadTransport({
    networkOrigin: origin,
    status: activeStatus(1),
    store,
  }, "test-device-token");
  // reinstall on the SAME origin after the epoch rotates.
  const second = await installTeamMachineCloudPayloadTransport({
    networkOrigin: origin,
    status: activeStatus(2),
    store,
  }, "test-device-token");

  // persistent: the codec + keyring instances are reused, so orez's kept codec (id
  // unchanged) references the same, now-rehydrated keyring.
  assert.equal(second.codec, first.codec);
  assert.equal(second.keyring, first.keyring);
  assert.equal(second.codec.id, first.codec.id);

  // write epoch advanced to the acknowledged epoch 2 ...
  const current = await second.keyring.current();
  assert.equal(current?.epoch, 2);
  // ... while epoch 1 is retained for decrypting history.
  assert.deepEqual(await second.keyring.get(1), epoch1Key);
  assert.deepEqual(await second.keyring.get(2), epoch2Key);

  // behavioral: a push encoded through the persistent codec after rotation uses
  // epoch-2 ciphertext for new writes.
  const push = {
    mutations: [
      {
        type: "custom" as const,
        clientID: "test",
        id: 1,
        name: "cloud.applyBatch",
        args: [
          {
            version: 1,
            networkID,
            schemaID: "agentbus-cloud-v1",
            codecID: second.codec.compatibilityID,
            sourceID: "test",
            ackedSeq: 0,
            fromSeq: 1,
            sequenceEpoch: 1,
            throughSeq: 1,
            rows: [
              {
                version: 1,
                seq: 1,
                op: "put",
                table: "message",
                key: { id: "m1" },
                value: {
                  id: "m1",
                  session_id: "s1",
                  seq: 1,
                  kind: "assistant",
                  title: "hello",
                  body: "SECRET",
                  status: "complete",
                  options: null,
                  ts_ms: 1,
                },
              },
            ],
          },
        ],
      },
    ],
  };
  const encoded = await second.codec.encodePush(push as never);
  const encodedBody = (encoded as any).mutations[0].args[0].rows[0].value.body as string;
  assert.ok(!encodedBody.includes("SECRET"), "column value must be encrypted");
  assert.ok(encodedBody.startsWith("orez-e1.2."), `new write must use epoch 2, got ${encodedBody.slice(0, 12)}`);

  // out-of-order regression: overlapping installs (an ordinary config-change
  // refresh) must serialize per origin, so an older, slower hydrate cannot finish
  // after a newer one and clobber the shared keyring back to a stale epoch.
  {
    const raceNetwork = "racenet";
    const raceOrigin = `http://127.0.0.1:9945/${raceNetwork}`;
    let firstCall = true;
    let releaseGate: () => void = () => {};
    const gate = new Promise<void>((resolve) => {
      releaseGate = resolve;
    });
    const raceKeys = [storedKeyFor(raceNetwork, 1, epoch1Key), storedKeyFor(raceNetwork, 2, epoch2Key)];
    const raceStore: DeviceKeyStore = {
      async availability() {
        return { available: true as const, provider: "one-secure-store" as const };
      },
      async listDeviceKeys() {
        return [];
      },
      async saveDeviceKey() {},
      async removeDeviceKey() {},
      async listContentKeys(network) {
        // block only the first install's key read so a slower epoch-1 install
        // finishes after the epoch-2 install is queued behind it.
        if (network === raceNetwork && firstCall) {
          firstCall = false;
          await gate;
        }
        return raceKeys.map((entry) => ({ ...entry, key: entry.key.slice() }));
      },
      async saveContentKey() {},
      async removeContentKey() {},
    };
    const raceStatus = (epoch: number) =>
      ({ state: "active", current_epoch: epoch, network_id: raceNetwork }) as EncryptionEnrollmentStatusV1;

    const slow = installTeamMachineCloudPayloadTransport({
      networkOrigin: raceOrigin,
      status: raceStatus(1),
      store: raceStore,
    }, "test-device-token");
    const fast = installTeamMachineCloudPayloadTransport({
      networkOrigin: raceOrigin,
      status: raceStatus(2),
      store: raceStore,
    }, "test-device-token");
    releaseGate();
    const [, fastEntry] = await Promise.all([slow, fast]);
    // the later-invoked epoch-2 install wins; the stale epoch-1 hydrate does not
    // regress it.
    assert.equal((await fastEntry.keyring.current())?.epoch, 2);
    assert.deepEqual(await fastEntry.keyring.get(2), epoch2Key);
    assert.deepEqual(await fastEntry.keyring.get(1), epoch1Key);
  }

  // status-getter TOCTOU probe: the codec + keyring must bind the VALIDATED
  // network/epoch, not values a getter drifts to after validation. Each security
  // field is read exactly once, so a mutable status cannot rebind the codec.
  {
    const net1 = "toctnet1";
    const toctOrigin = `http://127.0.0.1:9946/${net1}`;
    let netReads = 0;
    let epochReads = 0;
    const drifting = {
      state: "active",
      get network_id() {
        netReads += 1;
        return netReads === 1 ? net1 : "toctnet2";
      },
      get current_epoch() {
        epochReads += 1;
        return epochReads === 1 ? 1 : 2;
      },
    } as unknown as EncryptionEnrollmentStatusV1;
    // the store holds keys for BOTH the validated and the drifted pair, so a
    // drifted read could otherwise "succeed" and bind the wrong network/epoch.
    const driftStore = memoryStore([storedKeyFor(net1, 1, epoch1Key), storedKeyFor("toctnet2", 2, epoch2Key)]);
    const entry = await installTeamMachineCloudPayloadTransport({
      networkOrigin: toctOrigin,
      status: drifting,
      store: driftStore,
    }, "test-device-token");
    assert.ok(entry.codec.id.includes(net1));
    assert.equal((await entry.keyring.current())?.epoch, 1);
    assert.equal(netReads, 1);
    assert.equal(epochReads, 1);
  }

  console.log("cloudTransportRotation.test.ts: persistent keyring rotates epoch, retains history, serializes installs, snapshots status");
} finally {
  flushHttpPullTransports();
}
