import { expect, test } from "bun:test";
import { ed25519 } from "@noble/curves/ed25519.js";

import { encodeBase64URL } from "../encryption/encoding";
import { fingerprintPublicKey } from "../encryption/enrollmentCrypto";
import {
  createFleetRegistryStore,
  parseFleetDevicePrincipal,
  parseFleetMembershipSnapshot,
  parseSignedFleetMembership,
  verifySignedFleetMembership,
  type FleetMembershipSnapshotV1,
  type FleetRegistryPersistence,
} from "./fleetRegistry";

const adminPin = pin("admin", 11);
const peerPin = pin("peer", 17);
const replacementPeerPin = pin("peer", 29);
const phonePrincipal = devicePrincipal("phone", 31);
const replacementPhonePrincipal = devicePrincipal("phone", 37);

test("signed snapshot envelope exact-key parses the coordinator identity and signature", () => {
  const signed = {
    version: 1,
    admin_identity_public_key: btoa(String.fromCharCode(...new Uint8Array(32).fill(5))),
    snapshot: snapshot(1, [member(adminPin)]),
    signature: btoa(String.fromCharCode(...new Uint8Array(64).fill(7))),
  };
  expect(parseSignedFleetMembership(signed).snapshot.revision).toBe(1);
  expect(() => parseSignedFleetMembership({ ...signed, edge_verified: true })).toThrow(
    "unknown or missing fields",
  );
  expect(() =>
    parseSignedFleetMembership({ ...signed, signature: signed.signature.slice(1) }),
  ).toThrow("invalid signed fleet membership");
});

test("signed snapshot verifies against the physical QR admin identity", () => {
  const privateKey = new Uint8Array(32).fill(41);
  const publicKey = standardBase64(ed25519.getPublicKey(privateKey));
  const fleetSnapshot = snapshot(1, [member(adminPin)]);
  const encoded = new TextEncoder().encode(JSON.stringify(fleetSnapshot));
  const domain = new TextEncoder().encode("agentbus-fleet-membership-v1");
  const payload = new Uint8Array(domain.length + 4 + encoded.length);
  payload.set(domain);
  new DataView(payload.buffer).setUint32(domain.length, encoded.length);
  payload.set(encoded, domain.length + 4);
  const signed = {
    version: 1,
    admin_identity_public_key: publicKey,
    snapshot: fleetSnapshot,
    signature: standardBase64(ed25519.sign(payload, privateKey)),
  };

  expect(verifySignedFleetMembership(signed, publicKey).snapshot.revision).toBe(1);
  expect(() =>
    verifySignedFleetMembership(
      { ...signed, snapshot: { ...fleetSnapshot, issued_at_ms: fleetSnapshot.issued_at_ms + 1 } },
      publicKey,
    ),
  ).toThrow("signature is invalid");
  expect(() =>
    verifySignedFleetMembership(
      signed,
      standardBase64(ed25519.getPublicKey(new Uint8Array(32).fill(43))),
    ),
  ).toThrow("does not match the physical QR anchor");
});

test("snapshot parser exact-key parses nested pins and normalizes machine order", () => {
  const parsed = parseFleetMembershipSnapshot(snapshot(1, [member(peerPin), member(adminPin)]));
  expect(parsed.machines.map((machine) => machine.encryption_key.machine_id)).toEqual([
    "admin",
    "peer",
  ]);

  expect(() =>
    parseFleetMembershipSnapshot({
      ...snapshot(1, [member(adminPin)]),
      edge_can_replace_keys: true,
    }),
  ).toThrow("unknown or missing fields");
  expect(() =>
    parseFleetMembershipSnapshot({
      ...snapshot(1, [member(adminPin)]),
      version: 2,
    }),
  ).toThrow("invalid fleet membership snapshot");
  expect(() =>
    parseFleetMembershipSnapshot(
      snapshot(1, [{ ...member(adminPin), untrusted_origin: "https://edge.invalid" }]),
    ),
  ).toThrow("fleet machine membership contains unknown or missing fields");
  expect(() =>
    parseFleetMembershipSnapshot(
      snapshot(1, [
        member(adminPin),
        member(peerPin),
        member({ ...peerPin, key_fingerprint: adminPin.key_fingerprint }),
      ]),
    ),
  ).toThrow("fingerprint mismatch");
  expect(() =>
    parseFleetMembershipSnapshot(
      snapshot(2, [
        member(adminPin),
        {
          ...member(replacementPeerPin),
          rotation: {
            ...rotation(peerPin.key_fingerprint, 2),
            accepted_from_edge: true,
          },
        },
      ]),
    ),
  ).toThrow("fleet key rotation contains unknown or missing fields");
  expect(() =>
    parseFleetMembershipSnapshot(
      snapshot(2, [
        member(adminPin),
        {
          ...member(replacementPeerPin),
          rotation: {
            ...rotation(peerPin.key_fingerprint, 2),
            version: 2,
          },
        },
      ]),
    ),
  ).toThrow("invalid fleet key rotation");
});

test("snapshot exact-key parses approved device principals and normalizes device order", () => {
  const tabletPrincipal = devicePrincipal("tablet", 43);
  const parsed = parseFleetMembershipSnapshot(
    snapshot(
      1,
      [member(adminPin)],
      [deviceMembership(tabletPrincipal), deviceMembership(phonePrincipal)],
    ),
  );
  expect(parsed.devices.map((device) => device.principal.device_id)).toEqual([
    "phone",
    "tablet",
  ]);
  expect(parseFleetDevicePrincipal(phonePrincipal)).toEqual(phonePrincipal);

  expect(() =>
    parseFleetMembershipSnapshot(
      snapshot(1, [member(adminPin)], [
        {
          ...deviceMembership(phonePrincipal),
          approved_by_edge: true,
        },
      ]),
    ),
  ).toThrow("fleet device membership contains unknown or missing fields");
  expect(() =>
    parseFleetDevicePrincipal({
      ...phonePrincipal,
      algorithm: "Ed25519",
    }),
  ).toThrow("invalid fleet device principal");
  expect(() =>
    parseFleetDevicePrincipal({
      ...phonePrincipal,
      key_fingerprint: adminPin.key_fingerprint,
    }),
  ).toThrow("fingerprint mismatch");
  expect(() =>
    parseFleetMembershipSnapshot(
      snapshot(
        1,
        [member(adminPin)],
        [deviceMembership(phonePrincipal), deviceMembership(phonePrincipal)],
      ),
    ),
  ).toThrow("repeats device phone");
});

test("snapshot parser rejects duplicate machines and rotations outside the issuing revision", () => {
  expect(() =>
    parseFleetMembershipSnapshot(snapshot(1, [member(adminPin), member(peerPin), member(peerPin)])),
  ).toThrow("repeats machine peer");

  expect(() =>
    parseFleetMembershipSnapshot(
      snapshot(4, [
        member(adminPin),
        member(
          replacementPeerPin,
          "active",
          rotation(peerPin.key_fingerprint, 3),
        ),
      ]),
    ),
  ).toThrow("not authorized by this snapshot");
  expect(() =>
    parseFleetMembershipSnapshot(
      snapshot(4, [
        member(adminPin),
        member(
          replacementPeerPin,
          "revoked",
          rotation(peerPin.key_fingerprint, 4),
        ),
      ]),
    ),
  ).toThrow("not authorized by this snapshot");
});

test("store persists and requires active machine pins and device principals", async () => {
  const memory = memoryPersistence();
  const store = await createFleetRegistryStore({
    networkID: "network-1",
    bootstrapAdminPin: adminPin,
    persistence: memory.persistence,
  });

  await store.applyAuthenticatedSnapshot(
    snapshot(
      1,
      [member(adminPin), member(peerPin)],
      [deviceMembership(phonePrincipal)],
    ),
    adminPin,
  );
  expect(store.requireMachinePin("peer")).toEqual(peerPin);
  expect(store.requireDevicePrincipal("phone")).toEqual(phonePrincipal);
  expect(memory.revision()).toBe(1);
  expect(() => store.requireMachinePin("unknown")).toThrow("not a trusted fleet member");
  expect(() => store.requireDevicePrincipal("unknown")).toThrow(
    "not an approved fleet principal",
  );

  const restored = await createFleetRegistryStore({
    networkID: "network-1",
    bootstrapAdminPin: adminPin,
    persistence: memory.persistence,
  });
  expect(restored.snapshot()?.revision).toBe(1);
  expect(restored.requireMachinePin("peer")).toEqual(peerPin);
  expect(restored.requireDevicePrincipal("phone")).toEqual(phonePrincipal);
});

test("revocation survives persistence and omitted members cannot bypass it", async () => {
  const memory = memoryPersistence();
  const store = await seededStore(memory.persistence);
  await store.applyAuthenticatedSnapshot(
    snapshot(2, [member(adminPin), member(peerPin, "revoked")]),
    adminPin,
  );
  expect(() => store.requireMachinePin("peer")).toThrow("machine peer is revoked");

  await expect(
    store.applyAuthenticatedSnapshot(snapshot(3, [member(adminPin)]), adminPin),
  ).rejects.toThrow("removed without revocation");
  expect(memory.revision()).toBe(2);

  const restored = await createFleetRegistryStore({
    networkID: "network-1",
    bootstrapAdminPin: adminPin,
    persistence: memory.persistence,
  });
  expect(() => restored.requireMachinePin("peer")).toThrow("machine peer is revoked");
});

test("rollback and same-revision forks are rejected without changing persistence", async () => {
  const memory = memoryPersistence();
  const store = await seededStore(memory.persistence);
  await store.applyAuthenticatedSnapshot(
    snapshot(3, [member(adminPin), member(peerPin, "revoked")]),
    adminPin,
  );

  // both inputs are valid protocol snapshots. The monotonic store, rather than
  // parsing, is the security boundary that rejects them.
  expect(parseFleetMembershipSnapshot(snapshot(2, [member(adminPin), member(peerPin)]))).toBeTruthy();
  await expect(
    store.applyAuthenticatedSnapshot(
      snapshot(2, [member(adminPin), member(peerPin)]),
      adminPin,
    ),
  ).rejects.toThrow("revision rollback");
  await expect(
    store.applyAuthenticatedSnapshot(
      snapshot(3, [member(adminPin), member(peerPin)]),
      adminPin,
    ),
  ).rejects.toThrow("revision fork");
  expect(memory.revision()).toBe(3);
  expect(() => store.requireMachinePin("peer")).toThrow("machine peer is revoked");
});

test("valid hostile replacement pin is refused without an explicit admin rotation", async () => {
  const memory = memoryPersistence();
  const store = await seededStore(memory.persistence);
  const hostile = snapshot(2, [member(adminPin), member(replacementPeerPin)]);

  // the attacker's key and fingerprint are internally valid, so the parser
  // accepts them. Only the predecessor transition guard can stop substitution.
  expect(
    parseFleetMembershipSnapshot(hostile).machines.find(
      (machine) => machine.encryption_key.machine_id === "peer",
    )?.encryption_key,
  ).toEqual(replacementPeerPin);
  await expect(store.applyAuthenticatedSnapshot(hostile, adminPin)).rejects.toThrow(
    "key replacement is not authorized",
  );
  expect(store.requireMachinePin("peer")).toEqual(peerPin);
  expect(memory.revision()).toBe(1);
});

test("newer admin-authorized rotation replaces exactly its declared predecessor", async () => {
  const memory = memoryPersistence();
  const store = await seededStore(memory.persistence);
  const rotated = snapshot(4, [
    member(adminPin),
    member(
      replacementPeerPin,
      "active",
      rotation(peerPin.key_fingerprint, 4),
    ),
  ]);

  await store.applyAuthenticatedSnapshot(rotated, adminPin);
  expect(store.requireMachinePin("peer")).toEqual(replacementPeerPin);
  expect(memory.revision()).toBe(4);

  await expect(
    store.applyAuthenticatedSnapshot(
      snapshot(5, [
        member(adminPin),
        member(
          peerPin,
          "active",
          rotation(adminPin.key_fingerprint, 5),
        ),
      ]),
      adminPin,
    ),
  ).rejects.toThrow("key replacement is not authorized");
  expect(store.requireMachinePin("peer")).toEqual(replacementPeerPin);
});

test("revoked key cannot reactivate, but a declared successor can replace it", async () => {
  const memory = memoryPersistence();
  const store = await seededStore(memory.persistence);
  await store.applyAuthenticatedSnapshot(
    snapshot(2, [member(adminPin), member(peerPin, "revoked")]),
    adminPin,
  );

  await expect(
    store.applyAuthenticatedSnapshot(
      snapshot(3, [member(adminPin), member(peerPin)]),
      adminPin,
    ),
  ).rejects.toThrow("cannot reactivate its revoked key");
  await store.applyAuthenticatedSnapshot(
    snapshot(4, [
      member(adminPin),
      member(
        replacementPeerPin,
        "active",
        rotation(peerPin.key_fingerprint, 4),
      ),
    ]),
    adminPin,
  );
  expect(store.requireMachinePin("peer")).toEqual(replacementPeerPin);
});

test("approved device revocation is durable and omission cannot erase its tombstone", async () => {
  const memory = memoryPersistence();
  const store = await seededStore(memory.persistence, [
    deviceMembership(phonePrincipal),
  ]);
  await store.applyAuthenticatedSnapshot(
    snapshot(
      2,
      [member(adminPin), member(peerPin)],
      [deviceMembership(phonePrincipal, "revoked")],
    ),
    adminPin,
  );
  expect(() => store.requireDevicePrincipal("phone")).toThrow("device phone is revoked");

  await expect(
    store.applyAuthenticatedSnapshot(
      snapshot(3, [member(adminPin), member(peerPin)]),
      adminPin,
    ),
  ).rejects.toThrow("device phone was removed without revocation");
  expect(memory.revision()).toBe(2);

  const restored = await createFleetRegistryStore({
    networkID: "network-1",
    bootstrapAdminPin: adminPin,
    persistence: memory.persistence,
  });
  expect(() => restored.requireDevicePrincipal("phone")).toThrow(
    "device phone is revoked",
  );
});

test("approved device key replacement requires a newer predecessor-bound admin rotation", async () => {
  const memory = memoryPersistence();
  const store = await seededStore(memory.persistence, [
    deviceMembership(phonePrincipal),
  ]);

  await expect(
    store.applyAuthenticatedSnapshot(
      snapshot(
        2,
        [member(adminPin), member(peerPin)],
        [deviceMembership(replacementPhonePrincipal)],
      ),
      adminPin,
    ),
  ).rejects.toThrow("device phone key replacement is not authorized");
  await store.applyAuthenticatedSnapshot(
    snapshot(
      3,
      [member(adminPin), member(peerPin)],
      [
        deviceMembership(
          replacementPhonePrincipal,
          "active",
          rotation(phonePrincipal.key_fingerprint, 3),
        ),
      ],
    ),
    adminPin,
  );
  expect(store.requireDevicePrincipal("phone")).toEqual(replacementPhonePrincipal);
  expect(memory.revision()).toBe(3);
});

test("revoked device principal cannot reactivate without a successor key", async () => {
  const memory = memoryPersistence();
  const store = await seededStore(memory.persistence, [
    deviceMembership(phonePrincipal),
  ]);
  await store.applyAuthenticatedSnapshot(
    snapshot(
      2,
      [member(adminPin), member(peerPin)],
      [deviceMembership(phonePrincipal, "revoked")],
    ),
    adminPin,
  );

  await expect(
    store.applyAuthenticatedSnapshot(
      snapshot(
        3,
        [member(adminPin), member(peerPin)],
        [deviceMembership(phonePrincipal)],
      ),
      adminPin,
    ),
  ).rejects.toThrow("device phone cannot reactivate its revoked key");
  expect(() => store.requireDevicePrincipal("phone")).toThrow("device phone is revoked");
  expect(memory.revision()).toBe(2);
});

test("device registry rejects rollback without restoring an earlier principal", async () => {
  const memory = memoryPersistence();
  const store = await seededStore(memory.persistence, [
    deviceMembership(phonePrincipal),
  ]);
  await store.applyAuthenticatedSnapshot(
    snapshot(
      3,
      [member(adminPin), member(peerPin)],
      [
        deviceMembership(
          replacementPhonePrincipal,
          "active",
          rotation(phonePrincipal.key_fingerprint, 3),
        ),
      ],
    ),
    adminPin,
  );

  await expect(
    store.applyAuthenticatedSnapshot(
      snapshot(
        2,
        [member(adminPin), member(peerPin)],
        [deviceMembership(phonePrincipal)],
      ),
      adminPin,
    ),
  ).rejects.toThrow("revision rollback");
  expect(store.requireDevicePrincipal("phone")).toEqual(replacementPhonePrincipal);
  expect(memory.revision()).toBe(3);
});

test("snapshot issuer must be the currently pinned admin", async () => {
  const memory = memoryPersistence();
  const store = await seededStore(memory.persistence);
  await expect(
    store.applyAuthenticatedSnapshot(
      snapshot(2, [member(adminPin), member(peerPin)]),
      pin("admin", 53),
    ),
  ).rejects.toThrow("not authenticated by the current admin");
  await expect(
    store.applyAuthenticatedSnapshot(
      {
        ...snapshot(2, [member(adminPin), member(peerPin)]),
        network_id: "attacker-network",
      },
      adminPin,
    ),
  ).rejects.toThrow("does not match the pinned network admin");
  expect(memory.revision()).toBe(1);
});

test("admin rotation is accepted only over the old admin carrier and changes the next issuer", async () => {
  const memory = memoryPersistence();
  const store = await seededStore(memory.persistence);
  const successorAdminPin = pin("admin", 41);
  const rotatedAdmin = snapshot(2, [
    member(
      successorAdminPin,
      "active",
      rotation(adminPin.key_fingerprint, 2),
    ),
    member(peerPin),
  ]);

  await store.applyAuthenticatedSnapshot(rotatedAdmin, adminPin);
  expect(store.requireMachinePin("admin")).toEqual(successorAdminPin);
  await expect(
    store.applyAuthenticatedSnapshot(
      snapshot(3, [member(successorAdminPin), member(peerPin)]),
      adminPin,
    ),
  ).rejects.toThrow("not authenticated by the current admin");
  await store.applyAuthenticatedSnapshot(
    snapshot(3, [member(successorAdminPin), member(peerPin)]),
    successorAdminPin,
  );
  expect(memory.revision()).toBe(3);
});

test("compare-and-set conflict reloads the winner before evaluating a stale candidate", async () => {
  const memory = memoryPersistence();
  const first = await seededStore(memory.persistence);
  const second = await createFleetRegistryStore({
    networkID: "network-1",
    bootstrapAdminPin: adminPin,
    persistence: memory.persistence,
  });

  await first.applyAuthenticatedSnapshot(
    snapshot(3, [member(adminPin), member(peerPin, "revoked")]),
    adminPin,
  );
  await expect(
    second.applyAuthenticatedSnapshot(
      snapshot(2, [member(adminPin), member(peerPin)]),
      adminPin,
    ),
  ).rejects.toThrow("revision rollback");
  expect(memory.revision()).toBe(3);
});

function pin(machineID: string, fill: number) {
  const publicKey = new Uint8Array(32).fill(fill);
  return {
    version: 1 as const,
    machine_id: machineID,
    public_key: encodeBase64URL(publicKey),
    key_fingerprint: fingerprintPublicKey(publicKey),
  };
}

function member(
  encryptionKey: ReturnType<typeof pin>,
  state: "active" | "revoked" = "active",
  keyRotation: ReturnType<typeof rotation> | null = null,
) {
  return {
    version: 1 as const,
    state,
    encryption_key: encryptionKey,
    rotation: keyRotation,
  };
}

function devicePrincipal(deviceID: string, fill: number) {
  const publicKey = new Uint8Array(32).fill(fill);
  return {
    version: 1 as const,
    algorithm: "X25519" as const,
    device_id: deviceID,
    public_key: encodeBase64URL(publicKey),
    key_fingerprint: fingerprintPublicKey(publicKey),
  };
}

function deviceMembership(
  principal: ReturnType<typeof devicePrincipal>,
  state: "active" | "revoked" = "active",
  keyRotation: ReturnType<typeof rotation> | null = null,
) {
  return {
    version: 1 as const,
    state,
    principal,
    rotation: keyRotation,
  };
}

function rotation(previousFingerprint: string, revision: number) {
  return {
    version: 1 as const,
    previous_key_fingerprint: previousFingerprint,
    authorized_by_machine_id: adminPin.machine_id,
    authorized_at_revision: revision,
  };
}

function snapshot(
  revision: number,
  machines: readonly unknown[],
  devices: readonly unknown[] = [],
) {
  return {
    version: 1 as const,
    network_id: "network-1",
    revision,
    issued_at_ms: 1_800_000_000_000 + revision,
    admin_machine_id: adminPin.machine_id,
    machines,
    devices,
  };
}

function memoryPersistence(initial: FleetMembershipSnapshotV1 | null = null) {
  let stored = initial;
  const persistence: FleetRegistryPersistence = {
    load: async () => stored,
    compareAndSet: async (expectedRevision, next) => {
      if ((stored?.revision ?? null) !== expectedRevision) return false;
      stored = next;
      return true;
    },
  };
  return {
    persistence,
    revision: () => stored?.revision ?? null,
  };
}

function standardBase64(bytes: Uint8Array) {
  return btoa(String.fromCharCode(...bytes));
}

async function seededStore(
  persistence: FleetRegistryPersistence,
  devices: readonly ReturnType<typeof deviceMembership>[] = [],
) {
  const store = await createFleetRegistryStore({
    networkID: "network-1",
    bootstrapAdminPin: adminPin,
    persistence,
  });
  await store.applyAuthenticatedSnapshot(
    snapshot(1, [member(adminPin), member(peerPin)], devices),
    adminPin,
  );
  return store;
}
