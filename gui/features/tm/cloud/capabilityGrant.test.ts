import { x25519 } from "@noble/curves/ed25519.js";
import { sha256 } from "@noble/hashes/sha2.js";
import { expect, test } from "bun:test";

import { encodeBase64URL } from "../encryption/encoding";
import { verifyPinnedMachineKey } from "./capabilityRoute";
import {
  CAPABILITY_MAX_LIFETIME_MS,
  CAPABILITY_PROOF_SKEW_MS,
  CAPABILITY_REPLAY_CAPACITY,
  CAPABILITY_REPLAY_RETENTION_MS,
  CapabilityReplayGuard,
  deviceSharedSecret,
  createCapabilityProof,
  deriveStreamKey,
  mintCapabilityGrant,
  parseCapabilityGrant,
  verifyCapabilityGrant,
  verifyCapabilityProof,
  type CapabilityGrantV1,
} from "./capabilityGrant";

const machineGrantSecret = Uint8Array.from({ length: 32 }, (_, index) => index + 1);
const devicePrivateKey = Uint8Array.from({ length: 32 }, (_, index) => (index * 7 + 3) & 0xff);
const machinePrivateKey = Uint8Array.from({ length: 32 }, (_, index) => (index * 11 + 5) & 0xff);
const devicePublicKey = x25519.getPublicKey(devicePrivateKey);
const machinePublicKey = x25519.getPublicKey(machinePrivateKey);

const randomBytes = (length: number) =>
  Uint8Array.from({ length }, (_, index) => (index * 13 + 7) & 0xff);
const uniqueRandomBytes = (seed: number) => (length: number) =>
  Uint8Array.from({ length }, (_, index) => (index * 13 + seed) & 0xff);

const NOW = 1_800_000_000_000;

const machineFingerprint = encodeBase64URL(sha256(machinePublicKey));
const machineRoute = {
  version: 1 as const,
  session_id: "session-1",
  machine_id: "machine-1",
  state: "running" as const,
  tunnel_origin: "https://machine-1.example.com",
  tailscale_origins: [],
  machine_public_key: encodeBase64URL(machinePublicKey),
  encryption_key_fingerprint: machineFingerprint,
  online: true,
  lease_expires_at_ms: NOW + 600_000,
};
const machinePin = {
  version: 1 as const,
  machine_id: "machine-1",
  public_key: encodeBase64URL(machinePublicKey),
  key_fingerprint: machineFingerprint,
};
const pinnedMachine = verifyPinnedMachineKey({ route: machineRoute, pinned: machinePin });


function grant(overrides: Partial<Parameters<typeof mintCapabilityGrant>[0]> = {}) {
  return mintCapabilityGrant({
    networkID: "network-1",
    epoch: 4,
    grantID: "grant-1",
    machineID: "machine-1",
    sessionID: "session-1",
    scope: { methods: ["GET", "WS"], path_prefix: "/session/session-1" },
    deviceKeyFingerprint: encodeBase64URL(sha256(devicePublicKey)),
    machineGrantSecret,
    issuedAtMs: NOW,
    lifetimeMs: 60_000,
    randomBytes,
    ...overrides,
  });
}

function proofFor(
  issued: CapabilityGrantV1,
  overrides: Partial<Parameters<typeof createCapabilityProof>[0]> = {},
) {
  return createCapabilityProof({
    grant: issued,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "GET",
    path: "/session/session-1/terminal",
    body: new Uint8Array(),
    issuedAtMs: NOW,
    randomBytes: uniqueRandomBytes(21),
    ...overrides,
  });
}

function verify(
  issued: CapabilityGrantV1,
  proof: ReturnType<typeof createCapabilityProof>,
  overrides: Partial<Parameters<typeof verifyCapabilityProof>[0]> = {},
) {
  verifyCapabilityProof({
    grant: issued,
    proof,
    machineGrantSecret,
    machineID: "machine-1",
    networkID: "network-1",
    epoch: 4,
    machinePrivateKey,
    devicePublicKey,
    method: "GET",
    path: "/session/session-1/terminal",
    body: new Uint8Array(),
    nowMs: NOW,
    replayStore: new CapabilityReplayGuard(),
    ...overrides,
  });
}

test("a minted grant verifies on the issuing machine and carries no plaintext secret", () => {
  const issued = grant();
  expect(() =>
    verifyCapabilityGrant({
      grant: issued,
      machineGrantSecret,
      machineID: "machine-1",
      networkID: "network-1",
      epoch: 4,
      nowMs: NOW,
    }),
  ).not.toThrow();
  // the grant is relayed through the edge, so it must not leak either secret.
  const wire = JSON.stringify(issued);
  expect(wire).not.toContain(encodeBase64URL(machineGrantSecret));
  expect(wire).not.toContain(encodeBase64URL(devicePrivateKey));
});

test("every signed grant field is tamper-evident", () => {
  const issued = grant();
  const tampered: Partial<CapabilityGrantV1>[] = [
    { machine_id: "machine-2" },
    { session_id: "session-2" },
    { network_id: "network-2" },
    { epoch: 5 },
    { grant_id: "grant-2" },
    { device_key_fingerprint: encodeBase64URL(sha256(machinePublicKey)) },
    { expires_at_ms: issued.expires_at_ms + 60_000 },
    { scope: { methods: ["GET", "POST", "WS"], path_prefix: "/" } },
  ];
  for (const patch of tampered) {
    expect(() =>
      verifyCapabilityGrant({
        grant: { ...issued, ...patch } as CapabilityGrantV1,
        machineGrantSecret,
        machineID: "machine-1",
        networkID: "network-1",
        epoch: 4,
        nowMs: NOW,
      }),
    ).toThrow();
  }
});

test("a grant minted by another machine's secret is rejected", () => {
  const foreign = mintCapabilityGrant({
    networkID: "network-1",
    epoch: 4,
    grantID: "grant-1",
    machineID: "machine-1",
    sessionID: "session-1",
    scope: { methods: ["GET"], path_prefix: "/session/session-1" },
    deviceKeyFingerprint: encodeBase64URL(sha256(devicePublicKey)),
    machineGrantSecret: new Uint8Array(32).fill(9),
    issuedAtMs: NOW,
    lifetimeMs: 60_000,
    randomBytes,
  });
  expect(() =>
    verifyCapabilityGrant({
      grant: foreign,
      machineGrantSecret,
      machineID: "machine-1",
      networkID: "network-1",
      epoch: 4,
      nowMs: NOW,
    }),
  ).toThrow();
});

test("grants expire and cannot outlive the maximum lifetime", () => {
  const issued = grant();
  expect(() =>
    verifyCapabilityGrant({
      grant: issued,
      machineGrantSecret,
      machineID: "machine-1",
      networkID: "network-1",
      epoch: 4,
      nowMs: issued.expires_at_ms,
    }),
  ).toThrow(/expired/);
  expect(() => grant({ lifetimeMs: CAPABILITY_MAX_LIFETIME_MS + 1 })).toThrow();
});

test("an enrolled device cannot widen its own scope with a self-minted grant", () => {
  // the escalation this guards: an enrolled device holds a real device key, so
  // it can always produce a valid possession proof. If the proof path trusted
  // the grant without checking the machine MAC, that device could hand itself
  // any scope it liked.
  const selfMinted = mintCapabilityGrant({
    networkID: "network-1",
    epoch: 4,
    grantID: "grant-1",
    machineID: "machine-1",
    sessionID: null,
    scope: { methods: ["GET", "POST", "WS"], path_prefix: "/" },
    deviceKeyFingerprint: encodeBase64URL(sha256(devicePublicKey)),
    machineGrantSecret: new Uint8Array(32).fill(9),
    issuedAtMs: NOW,
    lifetimeMs: 60_000,
    randomBytes,
  });
  const proof = createCapabilityProof({
    grant: selfMinted,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "POST",
    path: "/session/other/stop",
    body: new Uint8Array(),
    issuedAtMs: NOW,
    randomBytes: uniqueRandomBytes(51),
  });
  expect(() =>
    verify(selfMinted, proof, { method: "POST", path: "/session/other/stop" }),
  ).toThrow(/signature is invalid/);
});

test("two valid grants sharing a grant_id are not interchangeable", () => {
  // grant_id is caller-supplied and uniqueness is not enforced, so the crypto
  // must not treat network+epoch+grant_id as the grant's identity. Binding
  // grant.mac is what separates these two.
  const first = grant();
  const second = grant({ randomBytes: uniqueRandomBytes(77) });
  expect(second.grant_id).toBe(first.grant_id);
  expect(second.mac).not.toBe(first.mac);

  const proof = proofFor(first);
  expect(() => verify(first, proof)).not.toThrow();
  // the same proof presented against the other grant must not verify.
  expect(() => verify(second, proof)).toThrow();

  const deviceSecret = deviceSharedSecret({ devicePrivateKey, machineKey: pinnedMachine });
  const keyFor = (issued: CapabilityGrantV1) =>
    encodeBase64URL(
      deriveStreamKey({
        sharedSecret: deviceSecret,
        grant: issued,
        streamID: "stream-1",
        direction: "machine-to-device",
      }),
    );
  expect(keyFor(first)).not.toBe(keyFor(second));
});

test("a self-consistent grant from another network or epoch is refused", () => {
  // a machine reusing one grant secret across contexts would otherwise accept
  // a perfectly valid grant minted for a different network or a retired epoch.
  const otherNetwork = grant({ networkID: "network-2" });
  expect(() =>
    verifyCapabilityGrant({
      grant: otherNetwork,
      machineGrantSecret,
      machineID: "machine-1",
      networkID: "network-1",
      epoch: 4,
      nowMs: NOW,
    }),
  ).toThrow(/different network/);

  const otherEpoch = grant({ epoch: 3 });
  expect(() =>
    verifyCapabilityGrant({
      grant: otherEpoch,
      machineGrantSecret,
      machineID: "machine-1",
      networkID: "network-1",
      epoch: 4,
      nowMs: NOW,
    }),
  ).toThrow(/different epoch/);
});

test("an invalid clock is refused instead of disabling every time check", () => {
  // NaN makes <, >= and Math.abs comparisons all false, so an unvalidated
  // clock would accept an expired grant.
  const issued = grant();
  for (const nowMs of [Number.NaN, undefined as unknown as number, -1, 1.5]) {
    expect(() =>
      verifyCapabilityGrant({
        grant: issued,
        machineGrantSecret,
        machineID: "machine-1",
        networkID: "network-1",
        epoch: 4,
        nowMs,
      }),
    ).toThrow(/positive safe integer/);
  }
  // specifically: an expired grant must not slip through on a NaN clock.
  expect(() => verify(issued, proofFor(issued), { nowMs: Number.NaN })).toThrow();
});

test("one device cannot burn another device's proof nonce", () => {
  // hostile edge reveals a victim's nonce to a malicious enrolled device; the
  // attacker submits it first under its own grant. A guard keyed on the bare
  // nonce would then reject the victim's genuine proof as a replay.
  const attackerPrivate = Uint8Array.from({ length: 32 }, (_, index) => (index * 5 + 2) & 0xff);
  const attackerGrant = grant({
    grantID: "grant-attacker",
    deviceKeyFingerprint: encodeBase64URL(sha256(x25519.getPublicKey(attackerPrivate))),
  });
  const victimGrant = grant();
  const sharedNonceSource = uniqueRandomBytes(64);

  const replayStore = new CapabilityReplayGuard();
  const attackerProof = createCapabilityProof({
    grant: attackerGrant,
    devicePrivateKey: attackerPrivate,
    machineKey: pinnedMachine,
    method: "GET",
    path: "/session/session-1/terminal",
    body: new Uint8Array(),
    issuedAtMs: NOW,
    randomBytes: sharedNonceSource,
  });
  verify(attackerGrant, attackerProof, {
    replayStore,
    devicePublicKey: x25519.getPublicKey(attackerPrivate),
  });

  const victimProof = proofFor(victimGrant, { randomBytes: sharedNonceSource });
  expect(victimProof.nonce).toBe(attackerProof.nonce);
  // same nonce, different grant: the victim must still get through.
  expect(() => verify(victimGrant, victimProof, { replayStore })).not.toThrow();
});

test("the replay guard refuses at capacity rather than evicting live entries", () => {
  // evicting to make room would let an attacker flush the table and replay
  // whatever it displaced, trading a denial of service for a bypass.
  const replayStore = new CapabilityReplayGuard();
  const issued = grant();
  for (let index = 0; index < CAPABILITY_REPLAY_CAPACITY; index++) {
    replayStore.consume({
      grantMac: issued.mac,
      nonce: `nonce-${index}`,
      issuedAtMs: NOW,
      nowMs: NOW,
      replayUntilMs: NOW + CAPABILITY_REPLAY_RETENTION_MS,
    });
  }
  expect(replayStore.size).toBe(CAPABILITY_REPLAY_CAPACITY);
  expect(() =>
    replayStore.consume({
      grantMac: issued.mac,
      nonce: "one-too-many",
      issuedAtMs: NOW,
      nowMs: NOW,
      replayUntilMs: NOW + CAPABILITY_REPLAY_RETENTION_MS,
    }),
  ).toThrow(/at capacity/);
  // the earlier entries are still remembered, so replay is still refused.
  expect(() =>
    replayStore.consume({
      grantMac: issued.mac,
      nonce: "nonce-0",
      issuedAtMs: NOW,
      nowMs: NOW,
      replayUntilMs: NOW + CAPABILITY_REPLAY_RETENTION_MS,
    }),
  ).toThrow(/already used/);

  // entries past the retention window are dropped, which frees capacity.
  replayStore.prune(NOW + CAPABILITY_REPLAY_RETENTION_MS);
  expect(replayStore.size).toBe(0);
});

test("the replay guard refuses verification after the clock moves backward", () => {
  const replayStore = new CapabilityReplayGuard();
  replayStore.consume({
    grantMac: grant().mac,
    nonce: "first",
    issuedAtMs: NOW,
    nowMs: NOW,
    replayUntilMs: NOW + CAPABILITY_REPLAY_RETENTION_MS,
  });
  expect(() =>
    replayStore.consume({
      grantMac: grant().mac,
      nonce: "second",
      issuedAtMs: NOW - 1,
      nowMs: NOW - 1,
      replayUntilMs: NOW + CAPABILITY_REPLAY_RETENTION_MS - 1,
    }),
  ).toThrow(/clock moved backward/);
});

test("a valid grant is useless without the device private key", () => {
  const issued = grant();
  // the exact position of an attacker who intercepts a relayed grant.
  const attackerKey = Uint8Array.from({ length: 32 }, (_, index) => (index * 3 + 1) & 0xff);
  const forged = createCapabilityProof({
    grant: issued,
    devicePrivateKey: attackerKey,
    machineKey: pinnedMachine,
    method: "GET",
    path: "/session/session-1/terminal",
    body: new Uint8Array(),
    issuedAtMs: NOW,
    randomBytes: uniqueRandomBytes(31),
  });
  expect(() => verify(issued, forged)).toThrow();
});

test("a grant naming one device cannot be redeemed by another", () => {
  const otherPrivate = Uint8Array.from({ length: 32 }, (_, index) => (index * 5 + 2) & 0xff);
  const issued = grant({ deviceKeyFingerprint: encodeBase64URL(sha256(x25519.getPublicKey(otherPrivate))) });
  const proof = proofFor(issued);
  expect(() => verify(issued, proof)).toThrow(/device key/);
});

test("a proof is bound to its exact request line and body", () => {
  const issued = grant();
  const proof = proofFor(issued, {
    method: "GET",
    path: "/session/session-1/terminal",
    body: new TextEncoder().encode("original"),
  });
  const base = { body: new TextEncoder().encode("original") } as const;
  expect(() => verify(issued, proof, base)).not.toThrow();
  // swapping any bound part of the request must invalidate it.
  expect(() => verify(issued, proof, { ...base, path: "/session/session-1/diff" })).toThrow();
  expect(() => verify(issued, proof, { ...base, body: new TextEncoder().encode("swapped") })).toThrow();
});

test("scope is enforced by method and on path-segment boundaries", () => {
  const issued = grant({ scope: { methods: ["GET"], path_prefix: "/session/abc" } });
  expect(() =>
    proofFor(issued, { method: "POST", path: "/session/abc" }),
  ).toThrow(/method/);
  // the classic prefix bug: "/session/abc" must not authorize "/session/abcdef".
  expect(() => proofFor(issued, { path: "/session/abcdef" })).toThrow(/does not cover/);
  expect(() => proofFor(issued, { path: "/session/abc/terminal" })).not.toThrow();

  // a whole-origin prefix must actually cover everything: building the
  // boundary naively yields "//" and matches nothing.
  const wide = grant({ scope: { methods: ["GET"], path_prefix: "/" } });
  expect(() => proofFor(wide, { path: "/session/abc/terminal" })).not.toThrow();
  expect(() => proofFor(wide, { path: "/" })).not.toThrow();
});

test("a replayed proof is refused, and a bad request cannot burn a good nonce", () => {
  const issued = grant();
  const proof = proofFor(issued);
  const replayStore = new CapabilityReplayGuard();
  verify(issued, proof, { replayStore });
  expect(() => verify(issued, proof, { replayStore })).toThrow(/already used/);

  // an invalid proof carrying an unused nonce must not consume it.
  const fresh = new CapabilityReplayGuard();
  const good = proofFor(issued, { randomBytes: uniqueRandomBytes(41) });
  expect(() =>
    verify(issued, { ...good, body_hash: encodeBase64URL(sha256(new TextEncoder().encode("x"))) }, { replayStore: fresh }),
  ).toThrow();
  expect(() => verify(issued, good, { replayStore: fresh })).not.toThrow();
});

test("proofs outside the clock-skew window are refused", () => {
  // long-lived on purpose: with a 60s grant, expiry would mask the skew check.
  const issued = grant({ lifetimeMs: CAPABILITY_MAX_LIFETIME_MS });
  // a proof that arrives too late, and one stamped too far in the past. Both
  // are checked against nowMs while the grant itself is still valid, so this
  // exercises the proof window rather than grant expiry.
  expect(() => verify(issued, proofFor(issued), { nowMs: NOW + CAPABILITY_PROOF_SKEW_MS + 1 })).toThrow(
    /window/,
  );
  const stale = proofFor(issued, { issuedAtMs: NOW - CAPABILITY_PROOF_SKEW_MS - 1 });
  expect(() => verify(issued, stale, { nowMs: NOW })).toThrow(/window/);
  expect(() => verify(issued, proofFor(issued), { nowMs: NOW })).not.toThrow();
});

test("both sides derive the same secret, and stream keys are isolated per direction", () => {
  const issued = grant();
  const deviceSide = deviceSharedSecret({ devicePrivateKey, machineKey: pinnedMachine });

  const outbound = deriveStreamKey({
    sharedSecret: deviceSide,
    grant: issued,
    streamID: "stream-1",
    direction: "machine-to-device",
  });
  const inbound = deriveStreamKey({
    sharedSecret: deviceSide,
    grant: issued,
    streamID: "stream-1",
    direction: "device-to-machine",
  });
  const otherStream = deriveStreamKey({
    sharedSecret: deviceSide,
    grant: issued,
    streamID: "stream-2",
    direction: "machine-to-device",
  });
  // direction and stream id must each split the key space, or nonce reuse
  // across the duplex halves would leak plaintext.
  expect(encodeBase64URL(outbound)).not.toBe(encodeBase64URL(inbound));
  expect(encodeBase64URL(outbound)).not.toBe(encodeBase64URL(otherStream));

  // a stream key must not be derivable from the grant alone: it needs the DH
  // secret, which is exactly what keeps the edge out.
  const wrongSecret = deriveStreamKey({
    sharedSecret: new Uint8Array(32).fill(1),
    grant: issued,
    streamID: "stream-1",
    direction: "machine-to-device",
  });
  expect(encodeBase64URL(outbound)).not.toBe(encodeBase64URL(wrongSecret));
});

test("grants with unknown or missing fields are refused outright", () => {
  const issued = grant();
  expect(() => parseCapabilityGrant({ ...issued, extra: "field" })).toThrow(/forbidden/);
  const { mac: _mac, ...withoutMac } = issued;
  expect(() => parseCapabilityGrant(withoutMac)).toThrow();
  expect(() => parseCapabilityGrant({ ...issued, scope: { methods: [], path_prefix: "/" } })).toThrow();
  expect(() =>
    parseCapabilityGrant({ ...issued, scope: { methods: ["GET", "GET"], path_prefix: "/" } }),
  ).toThrow(/duplicate/);
  expect(() =>
    parseCapabilityGrant({ ...issued, scope: { methods: ["GET"], path_prefix: "/a/../b" } }),
  ).toThrow();
  expect(
    parseCapabilityGrant({
      ...issued,
      scope: { methods: ["GET"], path_prefix: "/api/share/view/cloud%20plan.md" },
    }).scope.path_prefix,
  ).toBe("/api/share/view/cloud%20plan.md");
  expect(() =>
    parseCapabilityGrant({
      ...issued,
      scope: { methods: ["GET"], path_prefix: "/api/share/view/%2e%2e/secret" },
    }),
  ).toThrow();
  expect(() =>
    parseCapabilityGrant({
      ...issued,
      scope: { methods: ["GET"], path_prefix: "/api/share/view/a%2Fb" },
    }),
  ).toThrow();
});
