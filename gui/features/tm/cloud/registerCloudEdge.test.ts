import assert from "node:assert/strict";

import { createUnavailableDeviceKeyStore } from "../encryption/deviceKeyStoreContract";
import { encodeBase64URL } from "../encryption/encoding";
import { fingerprintPublicKey } from "../encryption/enrollmentCrypto";
import type { EncryptionEnrollmentStatusV1 } from "../encryption/protocol";
import { getDiagnosticEvents } from "../diagnostics";
import { prepareCloudZeroConnection, registerPinnedCloudZeroResolver } from "./cloudZeroTarget";
import { registerAssembledCloudEdge, type CloudEdgeInputs } from "./registerCloudEdge";

// The edge only engages when an origin is configured for the build; without it
// prepareCloudZeroConnection short-circuits and EVERY assertion below would pass
// trivially for the wrong reason. Set it first, and count loader calls so the
// nulls are proven to be real refusals rather than a short-circuit.
const previousCloudOrigin = process.env.TM_CLOUD_ORIGIN;

try {
process.env.TM_CLOUD_ORIGIN = "https://edge.example.com/netA";

// This seam is the ONLY way the edge switches on, so what matters is that it
// cannot switch on without going through both gates, and that revoking it takes
// the edge back down. Driven through the REAL prepareCloudZeroConnection rather
// than by inspecting the resolver, so the assertions are about observable
// behaviour.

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
const store = createUnavailableDeviceKeyStore("registration test");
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

// the reason recorded for the most recent fail-closed, so a refusal can be proven
// to come from ASSEMBLY rather than from some later step that also yields null.
function lastFailClosedReason(): string {
  const failures = getDiagnosticEvents().filter((event) => event.name === "cloud.zero.fail_closed");
  const last = failures[failures.length - 1];
  return String((last?.details as { reason?: unknown } | undefined)?.reason ?? "");
}

const inputs: CloudEdgeInputs = {
  anchor: { cloud, machineEncryptionKey: pinnedMachineKey },
  status: activeStatus,
  store,
  auth: "bearer",
};

// registration is observable regardless of the flag: registering then revoking
// must leave NO resolver behind, which is what makes unpair take the edge down.
{
  const unregister = registerAssembledCloudEdge(async () => inputs);
  unregister();
  // with no resolver registered, the edge cannot operate even if configured.
  assert.equal(await prepareCloudZeroConnection(), null, "revoked registration leaves no live edge");
}

// a loader that reports "nothing yet" is absence, not refusal: no edge, no throw.
{
  let loads = 0;
  const unregister = registerAssembledCloudEdge(async () => { loads += 1; return null; });
  assert.equal(await prepareCloudZeroConnection(), null, "unpaired/unenrolled yields no edge");
  assert.equal(loads, 1, "the resolver really ran (not a configured-origin short-circuit)");
  unregister();
}

// a refusal (here: an enrollment for a DIFFERENT network than the QR pinned) must
// NOT produce a connection. prepareCloudZeroConnection catches the thrown refusal
// and fails closed, so the observable result is the same null — never a live edge.
{
  let loads = 0;
  const unregister = registerAssembledCloudEdge(async () => {
    loads += 1;
    return {
      ...inputs,
      status: { ...activeStatus, network_id: "netB" } as EncryptionEnrollmentStatusV1,
    };
  });
  assert.equal(await prepareCloudZeroConnection(), null, "wrong-network enrollment never yields a live edge");
  assert.equal(loads, 1, "the refusal came from assembly, not a short-circuit");
  assert.match(
    lastFailClosedReason(),
    /does not match the network pinned by the QR/,
    "the null is the expected-network refusal itself, not an unrelated later failure",
  );
  unregister();
}

// a missing pin is likewise refused rather than quietly producing an unpinned edge.
{
  const unregister = registerAssembledCloudEdge(async () => ({ ...inputs, anchor: { cloud } }));
  assert.equal(await prepareCloudZeroConnection(), null, "missing QR pin never yields a live edge");
  assert.match(lastFailClosedReason(), /QR-pinned machine key/, "the null is the missing-pin refusal itself");
  unregister();
}

// the loader is consulted per resolution, not cached at registration: an anchor
// that disappears (sign-out) stops producing an edge without re-registering.
{
  let current: CloudEdgeInputs | null = inputs;
  const unregister = registerAssembledCloudEdge(async () => current);
  current = null;
  assert.equal(await prepareCloudZeroConnection(), null, "loader is re-consulted, so a cleared anchor drops the edge");
  unregister();
}

// leave no resolver registered for other tests in the same process.
registerPinnedCloudZeroResolver(undefined);
} finally {
  registerPinnedCloudZeroResolver(undefined);
  if (previousCloudOrigin === undefined) delete process.env.TM_CLOUD_ORIGIN;
  else process.env.TM_CLOUD_ORIGIN = previousCloudOrigin;
}

console.log("registerCloudEdge.test.ts: registration/revoke + absence vs refusal verified against a configured origin");
