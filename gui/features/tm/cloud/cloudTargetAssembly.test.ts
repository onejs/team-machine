import assert from "node:assert/strict";

import { createUnavailableDeviceKeyStore } from "../encryption/deviceKeyStoreContract";
import { encodeBase64URL } from "../encryption/encoding";
import { fingerprintPublicKey } from "../encryption/enrollmentCrypto";
import type { EncryptionEnrollmentStatusV1 } from "../encryption/protocol";
import { assembleBrowserCloudTarget, assembleCloudTarget } from "./cloudTargetAssembly";

// Assembly is the ENABLE gate for the edge path, so every refusal matters more
// than the success case: if it assembles a target it should not have, the phone
// turns on encrypted send against a network it was never paired to.
//
// Plain node:assert so it runs under `bun <file>`.

const machinePublicKey = new Uint8Array(32).fill(11);
const pinnedMachineKey = {
  version: 1 as const,
  machine_id: "mc-test",
  public_key: encodeBase64URL(machinePublicKey),
  key_fingerprint: fingerprintPublicKey(machinePublicKey),
};
const cloud = {
  version: 2 as const,
  origin: "https://edge.example.com/netA",
  networkID: "netA",
  deviceID: "phone-1",
  deviceToken: "phone-bearer",
  pairingUrl: "http://100.64.0.1:7777",
  adminIdentityPublicKey: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
};
const store = createUnavailableDeviceKeyStore("assembly test");
const activeStatus = {
  version: 1,
  state: "active",
  current_epoch: 1,
  network_id: "netA",
  enrollment_request_id: "enroll-1",
  recipient_device_id: "phone-1",
  recipient: {
    version: 1,
    algorithm: "X25519",
    public_key: encodeBase64URL(new Uint8Array(32).fill(7)),
    key_fingerprint: fingerprintPublicKey(new Uint8Array(32).fill(7)),
  },
  wrapped_epochs: [1],
  acknowledged_epochs: [1],
} as unknown as EncryptionEnrollmentStatusV1;

const base = { anchor: { cloud, machineEncryptionKey: pinnedMachineKey }, status: activeStatus, store, auth: "bearer" };

function expectRefusal(overrides: Record<string, unknown>, match: RegExp) {
  assert.throws(() => assembleCloudTarget({ ...base, ...overrides } as never), match);
}

// the happy path: origin comes from the QR anchor, not from anything the daemon said.
{
  const assembled = assembleCloudTarget(base);
  assert.equal(assembled.target.networkOrigin, "https://edge.example.com/netA");
  assert.equal(assembled.target.auth, "bearer");
  assert.equal(assembled.networkID, "netA");
  assert.equal(assembled.pinnedMachineKey.machine_id, "mc-test");
}

// Browser sessions carry the cookie as fetch credentials, never a daemon bearer.
{
  const assembled = assembleBrowserCloudTarget({ anchor: base.anchor, status: activeStatus, store });
  assert.equal(assembled.target.credentials, "include");
  assert.equal("auth" in assembled.target, false);
}

// no QR anchor -> no edge. Both halves are required.
expectRefusal({ anchor: { machineEncryptionKey: pinnedMachineKey } }, /paired edge from the QR/);
expectRefusal({ anchor: { cloud } }, /QR-pinned machine key/);

// THE expected-network gate: a perfectly valid enrollment for a DIFFERENT network
// must not enable the edge.
expectRefusal(
  { status: { ...activeStatus, network_id: "netB" } as EncryptionEnrollmentStatusV1 },
  /does not match the network pinned by the QR/,
);

// an inactive or epoch-less enrollment cannot enable the edge.
expectRefusal(
  { status: { ...activeStatus, state: "pending", current_epoch: null } as EncryptionEnrollmentStatusV1 },
  /active encryption enrollment/,
);
expectRefusal(
  { status: { ...activeStatus, current_epoch: 0 } as unknown as EncryptionEnrollmentStatusV1 },
  /invalid encryption enrollment status/,
);

// an empty/blank bearer fails closed rather than assembling an unauthenticated target.
expectRefusal({ auth: "" }, /device bearer/);
expectRefusal({ auth: "   " }, /device bearer/);

// an internally inconsistent pin (fingerprint not derived from the key) is rejected
// HERE, rather than being handed to route verification later.
expectRefusal(
  { anchor: { cloud, machineEncryptionKey: { ...pinnedMachineKey, key_fingerprint: fingerprintPublicKey(new Uint8Array(32).fill(3)) } } },
  /fingerprint mismatch/,
);

// TOCTOU: a getter-backed status that changes network between reads must not be
// able to pass the gate with one value and hand back another. Every field is
// snapshotted once, so the returned target carries exactly what was validated.
{
  let reads = 0;
  const drifting = {
    ...activeStatus,
    get network_id() {
      reads += 1;
      return reads === 1 ? "netA" : "netB";
    },
  } as unknown as EncryptionEnrollmentStatusV1;
  const assembled = assembleCloudTarget({ ...base, status: drifting });
  // the gate read network_id exactly once; the target is bound to the QR origin
  // regardless of what later reads of the status would claim.
  assert.equal(assembled.target.networkOrigin, "https://edge.example.com/netA");
  assert.equal(assembled.networkID, "netA");
  assert.notEqual(assembled.target.status, drifting);
  assert.ok(Object.isFrozen(assembled));
  assert.ok(Object.isFrozen(assembled.target));
  assert.ok(Object.isFrozen(assembled.target.status));
  assert.ok(Object.isFrozen(assembled.target.status.recipient));
  assert.ok(Object.isFrozen(assembled.target.status.wrapped_epochs));
  assert.ok(Object.isFrozen(assembled.pinnedMachineKey));
}

console.log("cloudTargetAssembly.test.ts: enable gate + expected-network + fail-closed refusals verified");
