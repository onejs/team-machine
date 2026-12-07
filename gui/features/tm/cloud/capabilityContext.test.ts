import { x25519 } from "@noble/curves/ed25519.js";
import { sha256 } from "@noble/hashes/sha2.js";
import { expect, test } from "bun:test";

import { encodeBase64URL } from "../encryption/encoding";
import {
  requestContextV1,
  responseStreamID,
  socketDownStreamID,
  socketUpStreamID,
} from "./capabilityContext";
import {
  createCapabilityProof,
  deriveStreamKey,
  deviceSharedSecret,
  mintCapabilityGrant,
  type CapabilityGrantV1,
} from "./capabilityGrant";
import { verifyPinnedMachineKey } from "./capabilityRoute";

const grantSecret = Uint8Array.from({ length: 32 }, (_, index) => index + 1);
const machinePrivateKey = Uint8Array.from({ length: 32 }, (_, index) => (index * 11 + 5) & 0xff);
const machinePublicKey = x25519.getPublicKey(machinePrivateKey);
const devicePrivateKey = Uint8Array.from({ length: 32 }, (_, index) => (index * 7 + 3) & 0xff);
const devicePublicKey = x25519.getPublicKey(devicePrivateKey);
const NOW = 1_800_000_000_000;

const pinnedMachine = verifyPinnedMachineKey({
  route: {
    version: 1 as const,
    session_id: "session-1",
    machine_id: "machine-1",
    state: "running" as const,
    tunnel_origin: "https://machine-1.example.com",
    tailscale_origins: [],
    machine_public_key: encodeBase64URL(machinePublicKey),
    encryption_key_fingerprint: encodeBase64URL(sha256(machinePublicKey)),
    online: true,
    lease_expires_at_ms: NOW + 600_000,
  },
  pinned: {
    version: 1 as const,
    machine_id: "machine-1",
    public_key: encodeBase64URL(machinePublicKey),
    key_fingerprint: encodeBase64URL(sha256(machinePublicKey)),
  },
});

const grant = mintCapabilityGrant({
  networkID: "network-1",
  epoch: 4,
  grantID: "grant-1",
  machineID: "machine-1",
  sessionID: "session-1",
  scope: { methods: ["GET", "POST", "WS"], path_prefix: "/api/sessions/session-1" },
  deviceKeyFingerprint: encodeBase64URL(sha256(devicePublicKey)),
  machineGrantSecret: grantSecret,
  issuedAtMs: NOW,
  lifetimeMs: 60_000,
  randomBytes: (length) => Uint8Array.from({ length }, (_, index) => (index * 13 + 7) & 0xff),
});

function proofFor(path: string, seed: number, query = "") {
  return createCapabilityProof({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "GET",
    path,
    query,
    body: new Uint8Array(),
    issuedAtMs: NOW,
    randomBytes: (length) => Uint8Array.from({ length }, (_, index) => (index * 17 + seed) & 0xff),
  });
}

const keyFor = (streamID: string, issued: CapabilityGrantV1 = grant) =>
  encodeBase64URL(
    deriveStreamKey({
      sharedSecret: deviceSharedSecret({ devicePrivateKey, machineKey: pinnedMachine }),
      grant: issued,
      streamID,
      direction: "machine-to-device",
    }),
  );

test("two requests under one grant get unrelated response stream keys", () => {
  // the response-substitution attack: with one stream id per grant, every
  // concurrent request shared a key, so a relay could return response B as the
  // answer to request A and it would decrypt cleanly.
  const a = requestContextV1({
    grant,
    proof: proofFor("/api/sessions/session-1/diff", 1),
    carrier: "http",
  });
  const b = requestContextV1({
    grant,
    proof: proofFor("/api/sessions/session-1/source", 2),
    carrier: "http",
  });

  expect(a).not.toBe(b);
  expect(keyFor(responseStreamID(a))).not.toBe(keyFor(responseStreamID(b)));
});

test("even identical requests differ, because the proof nonce does", () => {
  // two legitimate reads of the same path must not share a key either, or a
  // relay could swap a stale response for a fresh one.
  const first = requestContextV1({
    grant,
    proof: proofFor("/api/sessions/session-1/diff", 3),
    carrier: "http",
  });
  const second = requestContextV1({
    grant,
    proof: proofFor("/api/sessions/session-1/diff", 4),
    carrier: "http",
  });
  expect(first).not.toBe(second);
  expect(keyFor(responseStreamID(first))).not.toBe(keyFor(responseStreamID(second)));
});

test("the context is stable for one proof, so both ends derive the same key", () => {
  const proof = proofFor("/api/sessions/session-1/diff", 5);
  expect(requestContextV1({ grant, proof, carrier: "http" })).toBe(
    requestContextV1({ grant, proof, carrier: "http" }),
  );
});

test("carrier semantics separate an HTTP context from a socket one", () => {
  // one proof must not authorize both an HTTP response and a socket stream
  // that share keys.
  const proof = proofFor("/api/sessions/session-1/terminal", 6);
  expect(requestContextV1({ grant, proof, carrier: "http" })).not.toBe(
    requestContextV1({ grant, proof, carrier: "ws:agentbus.v1" }),
  );
});

test("purpose tags keep response, socket-down and socket-up streams apart", () => {
  const context = requestContextV1({
    grant,
    proof: proofFor("/api/sessions/session-1/terminal", 7),
    carrier: "ws:agentbus.v1",
  });
  const ids = [responseStreamID(context), socketDownStreamID(context), socketUpStreamID(context)];
  expect(new Set(ids).size).toBe(3);
  // and each derives a distinct key, so a frame cannot reach the wrong parser.
  expect(new Set(ids.map((id) => keyFor(id))).size).toBe(3);
});

test("every proof field that changes the request changes the context", () => {
  const base = proofFor("/api/sessions/session-1/diff", 8);
  const context = requestContextV1({ grant, proof: base, carrier: "http" });

  for (const changed of [
    { ...base, path: "/api/sessions/session-1/source" },
    { ...base, query: "?range=0-1" },
    { ...base, method: "POST" as const },
    { ...base, body_hash: encodeBase64URL(sha256(new TextEncoder().encode("x"))) },
    { ...base, issued_at_ms: NOW + 1 },
    { ...base, nonce: encodeBase64URL(new Uint8Array(16).fill(9)) },
    { ...base, proof: encodeBase64URL(new Uint8Array(32).fill(9)) },
  ]) {
    expect(requestContextV1({ grant, proof: changed, carrier: "http" })).not.toBe(context);
  }
});

test("content type and body length separate two otherwise identical request contexts", () => {
  // without these in the context, two requests differing only in content type
  // derived the same stream key, so a relay could swap their responses.
  const base = createCapabilityProof({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "POST",
    path: "/api/sessions/session-1/diff",
    contentType: "application/json",
    body: new TextEncoder().encode("{}"),
    issuedAtMs: NOW,
    randomBytes: (length: number) => Uint8Array.from({ length }, (_, i) => (i * 3 + 1) & 0xff),
  });
  const context = requestContextV1({ grant, proof: base, carrier: "http" });

  for (const changed of [
    { ...base, content_type: "text/plain" },
    { ...base, body_length: base.body_length + 1 },
  ]) {
    expect(requestContextV1({ grant, proof: changed, carrier: "http" })).not.toBe(context);
  }
});

test("an HTTP proof and a WS proof over the same request do not share a signature", () => {
  // NOTE ON WHAT THIS DOES AND DOES NOT PROVE. The carrier field is in the
  // signed transcript for spec byte-compatibility (section 1 field 6), but it
  // is a pure function of method, which is also bound. So removing carrier
  // does not change any observable behaviour and NO test can isolate it. This
  // test verifies the property that matters (the two proofs differ); it does
  // not verify the carrier field, and claiming otherwise would be false.
  const httpProof = createCapabilityProof({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "GET",
    path: "/api/sessions/session-1/terminal",
    body: new Uint8Array(),
    issuedAtMs: NOW,
    randomBytes: (length: number) => Uint8Array.from({ length }, (_, i) => (i * 7 + 2) & 0xff),
  });
  const wsProof = createCapabilityProof({
    grant,
    devicePrivateKey,
    machineKey: pinnedMachine,
    method: "WS",
    path: "/api/sessions/session-1/terminal",
    body: new Uint8Array(),
    issuedAtMs: NOW,
    randomBytes: (length: number) => Uint8Array.from({ length }, (_, i) => (i * 7 + 2) & 0xff),
  });

  // same nonce, same path, same everything except the carrier: the signatures
  // must still differ, which only holds if the carrier is in the transcript.
  expect(wsProof.nonce).toBe(httpProof.nonce);
  expect(wsProof.proof).not.toBe(httpProof.proof);
});
