import { x25519 } from "@noble/curves/ed25519.js";
import { sha256 } from "@noble/hashes/sha2.js";
import { expect, test } from "bun:test";

import { encodeBase64URL } from "../encryption/encoding";
import { mintCapabilityGrant } from "./capabilityGrant";
import { decodeCapabilityResponseFrame } from "./capabilityResponseFrame.ios";
import {
  CAPABILITY_STREAM_MAX_CHUNK_BYTES,
  CapabilityStreamGuard,
  openCapabilityStream,
  parseCapabilityStreamDescriptor,
} from "./streamFraming";

const machineGrantSecret = Uint8Array.from({ length: 32 }, (_, index) => index + 1);
const devicePrivateKey = Uint8Array.from({ length: 32 }, (_, index) => (index * 7 + 3) & 0xff);
const machinePrivateKey = Uint8Array.from({ length: 32 }, (_, index) => (index * 11 + 5) & 0xff);
const devicePublicKey = x25519.getPublicKey(devicePrivateKey);

const randomBytes = (length: number) =>
  Uint8Array.from({ length }, (_, index) => (index * 13 + 7) & 0xff);
const seededRandomBytes = (seed: number) => (length: number) =>
  Uint8Array.from({ length }, (_, index) => (index * 3 + seed) & 0xff);

const NOW = 1_800_000_000_000;

/** Stands in for a real CSPRNG: fresh bytes on every call, not a fixed pattern. */
function countingRandomBytes() {
  let counter = 0;
  return (length: number) => {
    counter += 1;
    return Uint8Array.from({ length }, (_, index) => (index * 31 + counter * 97) & 0xff);
  };
}

function makeGrant(grantID = "grant-1", seed = 7) {
  return mintCapabilityGrant({
    networkID: "network-1",
    epoch: 4,
    grantID,
    machineID: "machine-1",
    sessionID: "session-1",
    scope: { methods: ["WS"], path_prefix: "/session/session-1" },
    deviceKeyFingerprint: encodeBase64URL(sha256(devicePublicKey)),
    machineGrantSecret,
    issuedAtMs: NOW,
    lifetimeMs: 60_000,
    randomBytes: (length: number) =>
      Uint8Array.from({ length }, (_, index) => (index * 13 + seed) & 0xff),
  });
}

const grant = makeGrant();
// machine side of the DH; the module no longer exports a raw-key helper, and
// a test standing in for the machine may compute it directly.
const sharedSecret = x25519.getSharedSecret(machinePrivateKey, devicePublicKey);

function open(seed = 1, streamID = `stream-${seed}`) {
  const { descriptor, encoder } = openCapabilityStream({
    grant,
    streamID,
    direction: "machine-to-device",
    sharedSecret,
    randomBytes: seededRandomBytes(seed),
  });
  const decoder = new CapabilityStreamGuard().openDecoder({ grant, descriptor, sharedSecret });
  return { descriptor, encoder, decoder };
}

const text = (value: string) => new TextEncoder().encode(value);
const read = (value: Uint8Array) => new TextDecoder().decode(value);

test("a terminal stream round-trips in order and never carries plaintext on the wire", () => {
  const { encoder, decoder } = open();
  const chunks = ["$ ls\r\n", "README.md\r\n", "done\r\n"];

  const frames = chunks.map((chunk, index) =>
    encoder.encode(text(chunk), { final: index === chunks.length - 1 }),
  );
  for (const frame of frames) {
    // the edge relays these bytes; none of the terminal output may be readable.
    expect(read(frame)).not.toContain("README.md");
    expect(read(frame)).not.toContain("$ ls");
  }

  const output = frames.map((frame) => decoder.decode(frame));
  expect(output.map((entry) => read(entry.plaintext))).toEqual(chunks);
  expect(output.at(-1)?.final).toBe(true);
  expect(() => decoder.finish()).not.toThrow();
});

test("every opened stream gets a distinct nonce space, so no two encoders collide", () => {
  // the two-time-pad guard: a second encoder over one descriptor would restart
  // at sequence 0 and reuse live nonces. openCapabilityStream is the only way
  // to build an encoder, and it always mints a fresh descriptor.
  const source = countingRandomBytes();
  const first = openCapabilityStream({
    grant,
    streamID: "same-id",
    direction: "machine-to-device",
    sharedSecret,
    randomBytes: source,
  });
  const second = openCapabilityStream({
    grant,
    streamID: "same-id",
    direction: "machine-to-device",
    sharedSecret,
    randomBytes: source,
  });
  expect(second.descriptor.base_nonce).not.toBe(first.descriptor.base_nonce);

  // same plaintext, same sequence number, different ciphertext body.
  const a = first.encoder.encode(text("identical plaintext"), { final: false });
  const b = second.encoder.encode(text("identical plaintext"), { final: false });
  expect(encodeBase64URL(a)).not.toBe(encodeBase64URL(b));
});

test("a captured stream cannot be replayed by re-presenting its descriptor", () => {
  const guard = new CapabilityStreamGuard();
  const { descriptor, encoder } = openCapabilityStream({
    grant,
    streamID: "victim",
    direction: "machine-to-device",
    sharedSecret,
    randomBytes,
  });
  const captured = [
    encoder.encode(text("line one"), { final: false }),
    encoder.encode(text("line two"), { final: true }),
  ];

  const live = guard.openDecoder({ grant, descriptor, sharedSecret });
  expect(read(live.decode(captured[0]).plaintext)).toBe("line one");
  expect(read(live.decode(captured[1]).plaintext)).toBe("line two");

  // the edge replays the whole stream, descriptor included. Without the guard
  // this would build matching keys and accept every frame as new.
  expect(() => guard.openDecoder({ grant, descriptor, sharedSecret })).toThrow(
    /already opened/,
  );
});

test("reordered, dropped, and duplicated chunks are all refused", () => {
  const { encoder, decoder } = open();
  const first = encoder.encode(text("one"), { final: false });
  const second = encoder.encode(text("two"), { final: false });

  const skipping = open(9);
  expect(() => skipping.decoder.decode(second)).toThrow(/out of order/);
  expect(() => skipping.decoder.decode(skipping.encoder.encode(text("fresh"), { final: true }))).toThrow(
    /has failed/,
  );

  expect(decoder.decode(first).plaintext).toEqual(text("one"));
  expect(() => decoder.decode(first)).toThrow(/out of order/);
  expect(() => decoder.decode(second)).toThrow(/has failed/);
});

test("a truncated stream fails closed instead of returning a short body", () => {
  const { encoder, decoder } = open();
  decoder.decode(encoder.encode(text("part one"), { final: false }));
  // connection dies here, before the final chunk.
  expect(() => decoder.finish()).toThrow(/before its final chunk/);
  expect(() => decoder.decode(encoder.encode(text("too late"), { final: true }))).toThrow(
    /has failed/,
  );
});

test("nothing may follow the final chunk", () => {
  const { encoder, decoder } = open();
  decoder.decode(encoder.encode(text("only"), { final: true }));
  expect(() => encoder.encode(text("after"), { final: false })).toThrow(/already closed/);
  expect(decoder.isClosed).toBe(true);
});

test("a tampered frame, flag, or sequence fails authentication", () => {
  const { descriptor, encoder } = open();
  const frame = encoder.encode(text("sensitive"), { final: false });
  const fresh = () =>
    new CapabilityStreamGuard().openDecoder({ grant, descriptor, sharedSecret });

  const flipped = Uint8Array.from(frame);
  flipped[flipped.length - 1] ^= 0x01;
  expect(() => fresh().decode(flipped)).toThrow();

  // the final flag is inside the associated data, so flipping it must fail.
  const reflagged = Uint8Array.from(frame);
  reflagged[1] |= 0x01;
  expect(() => fresh().decode(reflagged)).toThrow();

  const resequenced = Uint8Array.from(frame);
  resequenced[9] = 5;
  expect(() => fresh().decode(resequenced)).toThrow();

  expect(fresh().decode(frame).plaintext).toEqual(text("sensitive"));
});

test("an authentication failure permanently poisons the decoder", () => {
  const { descriptor, encoder } = open();
  const frame = encoder.encode(text("sensitive"), { final: true });
  const decoder = new CapabilityStreamGuard().openDecoder({ grant, descriptor, sharedSecret });
  const flipped = Uint8Array.from(frame);
  flipped[flipped.length - 1] ^= 1;
  expect(() => decoder.decode(flipped)).toThrow();
  expect(() => decoder.decode(frame)).toThrow(/has failed/);
  expect(() => decoder.finish()).toThrow(/has failed/);
});

test("a bulk response authenticates each chunk before accepting the next one", async () => {
  const { descriptor, encoder, decoder } = open();
  const small = text("metadata");
  const bulk = new Uint8Array(256 * 1024).fill(42);
  const prelude = encoder.encode(small, { final: false });
  const frame = encoder.encode(bulk, { final: false });
  const end = encoder.encode(new Uint8Array(), { final: true });
  expect(decodeCapabilityResponseFrame(decoder, prelude)).toEqual({ plaintext: small, final: false });
  const pending = decodeCapabilityResponseFrame(decoder, frame);
  expect(pending).toBeInstanceOf(Promise);
  expect(await pending).toEqual({ plaintext: bulk, final: false });
  expect(decodeCapabilityResponseFrame(decoder, end)).toEqual({
    plaintext: new Uint8Array(),
    final: true,
  });
  decoder.finish();

  const fresh = () => new CapabilityStreamGuard().openDecoder({ grant, descriptor, sharedSecret });
  const tampered = fresh();
  tampered.decode(prelude);
  const flipped = frame.slice();
  flipped[flipped.length - 1] ^= 1;
  await expect(decodeCapabilityResponseFrame(tampered, flipped)).rejects.toThrow();
  expect(() => tampered.decode(frame)).toThrow(/has failed/);

  const concurrent = fresh();
  concurrent.decode(prelude);
  const inFlight = decodeCapabilityResponseFrame(concurrent, frame);
  expect(() => concurrent.decode(end)).toThrow(/already decoding/);
  await expect(inFlight).rejects.toThrow(/has failed/);
});

test("frames never authenticate under a different stream, grant, or direction", () => {
  const streamOne = open(1);
  const frame = streamOne.encoder.encode(text("stream one"), { final: false });
  expect(() => open(2).decoder.decode(frame)).toThrow();

  // a DIFFERENT grant that happens to share grant_id: the derivation binds
  // grant.mac, so these keys must not line up.
  const twin = makeGrant("grant-1", 23);
  expect(twin.mac).not.toBe(grant.mac);
  expect(() =>
    new CapabilityStreamGuard()
      .openDecoder({ grant: twin, descriptor: streamOne.descriptor, sharedSecret })
      .decode(frame),
  ).toThrow();

  const inbound = new CapabilityStreamGuard().openDecoder({
    grant,
    descriptor: { ...streamOne.descriptor, direction: "device-to-machine" },
    sharedSecret,
  });
  expect(() => inbound.decode(frame)).toThrow();
});

test("a wrong shared secret cannot decrypt, which is what keeps the edge out", () => {
  const { descriptor, encoder } = open();
  const frame = encoder.encode(text("private"), { final: false });
  // the edge sees the grant and the descriptor, but never the DH secret.
  const edge = new CapabilityStreamGuard().openDecoder({
    grant,
    descriptor,
    sharedSecret: new Uint8Array(32).fill(4),
  });
  expect(() => edge.decode(frame)).toThrow();
});

test("bulk chunks work up to the cap and are refused past it", () => {
  const { encoder, decoder } = open();
  const large = new Uint8Array(CAPABILITY_STREAM_MAX_CHUNK_BYTES);
  for (let index = 0; index < large.length; index += 997) large[index] = index & 0xff;

  expect(decoder.decode(encoder.encode(large, { final: true })).plaintext).toEqual(large);
  expect(() =>
    open(3).encoder.encode(new Uint8Array(CAPABILITY_STREAM_MAX_CHUNK_BYTES + 1), { final: false }),
  ).toThrow(/too large/);
});

test("malformed frames and descriptors are refused", () => {
  expect(() => open().decoder.decode(new Uint8Array(4))).toThrow(/truncated/);
  const { descriptor, encoder } = open();
  const frame = encoder.encode(text("x"), { final: false });
  const fresh = () =>
    new CapabilityStreamGuard().openDecoder({ grant, descriptor, sharedSecret });

  const badVersion = Uint8Array.from(frame);
  badVersion[0] = 9;
  expect(() => fresh().decode(badVersion)).toThrow(/unsupported/);
  const badFlags = Uint8Array.from(frame);
  badFlags[1] = 0x80;
  expect(() => fresh().decode(badFlags)).toThrow(/unknown flags/);

  expect(() => parseCapabilityStreamDescriptor({ ...descriptor, extra: 1 })).toThrow(/forbidden/);
  expect(() => parseCapabilityStreamDescriptor({ ...descriptor, direction: "sideways" })).toThrow();
});

test("a parsed descriptor is canonical, with a primitive string nonce", () => {
  // the contract, not the mechanism: whatever a caller hands in, what comes
  // back is a plain validated descriptor. An earlier version coerced with
  // String(...) during validation and then returned the caller's object, so a
  // wrapper holding a valid nonce validated and survived into the descriptor.
  const { descriptor } = open();
  for (const nonce of [
    [descriptor.base_nonce],
    new String(descriptor.base_nonce),
    { toString: () => descriptor.base_nonce },
    null,
    12345,
  ]) {
    expect(() =>
      parseCapabilityStreamDescriptor({ ...descriptor, base_nonce: nonce as unknown as string }),
    ).toThrow();
  }

  const parsed = parseCapabilityStreamDescriptor({ ...descriptor });
  expect(typeof parsed.base_nonce).toBe("string");
  expect(parsed).toEqual(descriptor);
});
