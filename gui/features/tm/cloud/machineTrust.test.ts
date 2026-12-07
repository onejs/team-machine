import { expect, test } from "bun:test";

import { encodeBase64URL } from "../encryption/encoding";
import { fingerprintPublicKey } from "../encryption/enrollmentCrypto";
import { parsePinnedMachineEncryptionKey, verifyPinnedMachineRoute } from "./machineTrust";

const publicKey = new Uint8Array(32).fill(17);
const pin = {
  version: 1 as const,
  machine_id: "machine-1",
  public_key: encodeBase64URL(publicKey),
  key_fingerprint: fingerprintPublicKey(publicKey),
};
const route = {
  version: 1 as const,
  session_id: "session-1",
  machine_id: "machine-1",
  state: "running" as const,
  tunnel_origin: "https://machine.example.com",
  tailscale_origins: [],
  machine_public_key: pin.public_key,
  encryption_key_fingerprint: pin.key_fingerprint,
  online: true,
  lease_expires_at_ms: 100,
};

test("trusted pairing pin authenticates the lease machine key", () => {
  expect(parsePinnedMachineEncryptionKey(pin)).toEqual(pin);
  expect(verifyPinnedMachineRoute(route, pin)).toEqual(publicKey);
});

test("trusted pairing pin rejects a valid hostile-edge replacement key", () => {
  const attackerKey = new Uint8Array(32).fill(29);
  expect(() =>
    verifyPinnedMachineRoute(
      {
        ...route,
        machine_public_key: encodeBase64URL(attackerKey),
        encryption_key_fingerprint: fingerprintPublicKey(attackerKey),
      },
      pin,
    ),
  ).toThrow("does not match trusted pairing");
});
