import { expect, test } from "bun:test";

import { encodeBase64URL } from "../encryption/encoding";
import { fingerprintPublicKey } from "../encryption/enrollmentCrypto";
import type { FleetMembershipSnapshotV1 } from "./fleetRegistry";
import { createFleetRegistryPersistence } from "./fleetRegistryPersistenceCore";

test("secure fleet persistence compares revisions atomically and rejects corrupt state", async () => {
  let value: string | null = null;
  const persistence = createFleetRegistryPersistence({
    key: "fleet",
    host: {
      getItem: async () => value,
      setItem: async (_key, next) => {
        value = next;
      },
    },
  });
  const first = snapshot(1);
  expect(await persistence.compareAndSet(null, first)).toBeTrue();
  expect(await persistence.compareAndSet(null, snapshot(2))).toBeFalse();
  expect(await persistence.compareAndSet(1, snapshot(2))).toBeTrue();
  expect(await persistence.load()).toEqual(snapshot(2));

  value = '{"version":1,"revision":2}';
  await expect(persistence.compareAndSet(2, snapshot(3))).rejects.toThrow(
    "fleet membership snapshot",
  );
});

function snapshot(revision: number): FleetMembershipSnapshotV1 {
  const publicKey = new Uint8Array(32).fill(11);
  return {
    version: 1,
    network_id: "net-test",
    revision,
    issued_at_ms: revision,
    admin_machine_id: "mc-admin",
    machines: [
      {
        version: 1,
        state: "active",
        encryption_key: {
          version: 1,
          machine_id: "mc-admin",
          public_key: encodeBase64URL(publicKey),
          key_fingerprint: fingerprintPublicKey(publicKey),
        },
        rotation: null,
      },
    ],
    devices: [],
  };
}
