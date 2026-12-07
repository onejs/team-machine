import { xchacha20poly1305 } from "@noble/ciphers/chacha.js";

import { decodeBase64URL, encodeBase64URL, encodeProtocolContext } from "../encryption/encoding";
import {
  CAPABILITY_STREAM_SUITE,
  deriveStreamKey,
  type CapabilityGrantV1,
} from "./capabilityGrant";
import { decryptCapabilityChunk } from "./streamFramingWorker";

// Framing for the live/bulky half of the direct data plane: terminal streams,
// large diffs, file bodies, share payloads. These are far too hot and too big
// for the JSON command envelope, so they get a binary chunked AEAD instead.
//
// What the frame format has to defend against, given the edge can see and
// reorder anything it relays:
//
//   - reorder / drop  -> sequence number is bound into the AEAD associated
//                        data AND enforced as strictly consecutive on receive.
//   - replay          -> a per-stream random base nonce means a chunk from an
//                        earlier stream can never authenticate in a later one.
//   - truncation      -> the last chunk is explicitly flagged; a reader that
//                        stops early throws instead of returning a short body.
//   - nonce reuse     -> nonce is baseNonce||seq, and each direction derives a
//                        separate key, so the two halves cannot collide.
//
// The stream key comes off the capability grant's DH secret, never the network
// content key, so compromising a live terminal cannot decrypt stored history.

export const CAPABILITY_STREAM_VERSION = 1 as const;
export const CAPABILITY_STREAM_BASE_NONCE_BYTES = 16;
/** Bulk pulls chunk large; terminal writes are tiny. This caps a single frame. */
export const CAPABILITY_STREAM_MAX_CHUNK_BYTES = 1_048_576;
/** Frames are consecutive from zero, so this bounds a stream well past any real transfer. */
const MAX_SEQUENCE = Number.MAX_SAFE_INTEGER;

const FRAME_HEADER_BYTES = 10;
const FLAG_FINAL = 0x01;

export type CapabilityStreamDirection = "machine-to-device" | "device-to-machine";

export type CapabilityStreamDescriptorV1 = {
  readonly version: typeof CAPABILITY_STREAM_VERSION;
  readonly suite: typeof CAPABILITY_STREAM_SUITE;
  readonly stream_id: string;
  readonly direction: CapabilityStreamDirection;
  readonly base_nonce: string;
};

/**
 * Opens a stream: one fresh descriptor, one encoder, together.
 *
 * These are returned as a pair on purpose, and `CapabilityStreamEncoder` is
 * not constructible on its own. A descriptor fixes the key and the base nonce,
 * while an encoder always starts at sequence 0, so building a second encoder
 * from one descriptor re-encrypts under nonces already used. That is a
 * two-time pad: XOR the two ciphertexts and the plaintexts fall out. Making
 * the pair the only way to get an encoder turns "always use a fresh
 * descriptor" from a caller convention into something the API enforces.
 *
 * The descriptor rides the stream-open message so both ends derive the same
 * key and nonce space. The base nonce is not a secret; it only has to be
 * unique per stream.
 */
export function openCapabilityStream(options: {
  readonly grant: CapabilityGrantV1;
  readonly streamID: string;
  readonly direction: CapabilityStreamDirection;
  readonly sharedSecret: Uint8Array;
  readonly randomBytes: (length: number) => Uint8Array;
}): {
  readonly descriptor: CapabilityStreamDescriptorV1;
  readonly encoder: CapabilityStreamEncoder;
} {
  const baseNonce = options.randomBytes(CAPABILITY_STREAM_BASE_NONCE_BYTES);
  if (baseNonce.byteLength !== CAPABILITY_STREAM_BASE_NONCE_BYTES) {
    throw new Error("secure random source returned the wrong length");
  }
  const descriptor = parseCapabilityStreamDescriptor({
    version: CAPABILITY_STREAM_VERSION,
    suite: CAPABILITY_STREAM_SUITE,
    stream_id: options.streamID,
    direction: options.direction,
    base_nonce: encodeBase64URL(baseNonce),
  });
  return {
    descriptor,
    encoder: new CapabilityStreamEncoder(options.grant, descriptor, options.sharedSecret),
  };
}

class CapabilityStreamEncoder {
  private readonly key: Uint8Array;
  private readonly baseNonce: Uint8Array;
  private sequence = 0;
  private closed = false;
  private failed = false;

  constructor(
    private readonly grant: CapabilityGrantV1,
    private readonly descriptor: CapabilityStreamDescriptorV1,
    sharedSecret: Uint8Array,
  ) {
    this.descriptor = parseCapabilityStreamDescriptor(descriptor);
    this.baseNonce = decodeBase64URL(this.descriptor.base_nonce, CAPABILITY_STREAM_BASE_NONCE_BYTES);
    this.key = deriveStreamKey({
      sharedSecret,
      grant,
      streamID: this.descriptor.stream_id,
      direction: this.descriptor.direction,
    });
  }

  /** Encrypts one chunk. Pass `final: true` exactly once, to close the stream. */
  encode(plaintext: Uint8Array, options: { readonly final: boolean }): Uint8Array {
    if (this.failed) throw new Error("capability stream has failed");
    try {
      if (this.closed) throw new Error("capability stream is already closed");
      if (plaintext.byteLength > CAPABILITY_STREAM_MAX_CHUNK_BYTES) {
        throw new Error("capability stream chunk is too large");
      }
      if (this.sequence >= MAX_SEQUENCE) throw new Error("capability stream is exhausted");

      const sequence = this.sequence;
      const ciphertext = xchacha20poly1305(
        this.key,
        chunkNonce(this.baseNonce, sequence),
        chunkAssociatedData(this.grant, this.descriptor, sequence, options.final),
      ).encrypt(plaintext);

      this.sequence += 1;
      if (options.final) this.closed = true;
      return frame(sequence, options.final, ciphertext);
    } catch (error) {
      this.failed = true;
      throw error;
    }
  }

  get isClosed(): boolean {
    return this.closed;
  }
}

type DecodedChunk = { readonly plaintext: Uint8Array; readonly final: boolean };

class CapabilityStreamDecoder {
  private readonly key: Uint8Array;
  private readonly baseNonce: Uint8Array;
  private expected = 0;
  private closed = false;
  private failed = false;
  private decoding = false;

  constructor(
    private readonly grant: CapabilityGrantV1,
    private readonly descriptor: CapabilityStreamDescriptorV1,
    sharedSecret: Uint8Array,
  ) {
    this.descriptor = parseCapabilityStreamDescriptor(descriptor);
    this.baseNonce = decodeBase64URL(this.descriptor.base_nonce, CAPABILITY_STREAM_BASE_NONCE_BYTES);
    this.key = deriveStreamKey({
      sharedSecret,
      grant,
      streamID: this.descriptor.stream_id,
      direction: this.descriptor.direction,
    });
  }

  decode(input: Uint8Array): DecodedChunk;
  decode(input: Uint8Array, mode: "background"): Promise<DecodedChunk>;
  decode(input: Uint8Array, mode?: "background"): DecodedChunk | Promise<DecodedChunk> {
    if (this.failed) throw new Error("capability stream has failed");
    try {
      if (this.closed) throw new Error("capability stream is already closed");
      if (this.decoding) throw new Error("capability stream is already decoding a chunk");
      const { sequence, final, ciphertext } = unframe(input);
      // strict consecutive ordering: the underlying WS is ordered and reliable,
      // so any gap or repeat is tampering, not normal loss.
      if (sequence !== this.expected) throw new Error("capability stream chunk is out of order");

      const nonce = chunkNonce(this.baseNonce, sequence);
      const associatedData = chunkAssociatedData(this.grant, this.descriptor, sequence, final);
      if (mode === "background") {
        this.decoding = true;
        return decryptCapabilityChunk(this.key, nonce, associatedData, ciphertext).then(
          (plaintext) => {
            this.decoding = false;
            return this.acceptChunk(plaintext, final);
          },
          (error: unknown) => {
            this.decoding = false;
            this.failed = true;
            throw error;
          },
        );
      }
      const plaintext = xchacha20poly1305(this.key, nonce, associatedData).decrypt(ciphertext);
      return this.acceptChunk(plaintext, final);
    } catch (error) {
      this.failed = true;
      throw error;
    }
  }

  private acceptChunk(plaintext: Uint8Array, final: boolean): DecodedChunk {
    if (this.failed) throw new Error("capability stream has failed");
    this.expected += 1;
    if (final) this.closed = true;
    return { plaintext, final };
  }

  /**
   * Call when the transport ends. Throws unless a final chunk was seen, so a
   * cut connection surfaces as an error instead of a silently short body.
   */
  finish(): void {
    if (this.failed) throw new Error("capability stream has failed");
    if (!this.closed) {
      this.failed = true;
      throw new Error("capability stream ended before its final chunk");
    }
  }

  get isClosed(): boolean {
    return this.closed;
  }
}

/** Types only. Encoders come from openCapabilityStream, decoders from a guard. */
export type { CapabilityStreamEncoder, CapabilityStreamDecoder };

/** Cap on remembered stream openings, same fail-closed reasoning as the replay guard. */
export const CAPABILITY_STREAM_GUARD_CAPACITY = 4096;

/**
 * Receiver side of the single-use descriptor rule.
 *
 * The sender cannot reuse a descriptor because `openCapabilityStream` always
 * mints a fresh one. That is not enough on its own: a hostile edge can replay a
 * whole captured stream, descriptor and frames together, and a naive receiver
 * would build a decoder with matching keys and accept every chunk as new. So
 * the receiver refuses a descriptor it has already opened.
 *
 * Openings are remembered per authenticated grant, so grants expiring is what
 * ultimately bounds this. It refuses at capacity rather than evicting, since
 * evicting an entry is exactly what would let its stream be replayed.
 */
export class CapabilityStreamGuard {
  private readonly opened = new Set<string>();

  openDecoder(options: {
    readonly grant: CapabilityGrantV1;
    readonly descriptor: CapabilityStreamDescriptorV1;
    readonly sharedSecret: Uint8Array;
  }): CapabilityStreamDecoder {
    const descriptor = parseCapabilityStreamDescriptor(options.descriptor);
    // the base nonce is what fixes this stream's nonce space, so it is the
    // thing that must never be seen twice under one grant.
    const key = [
      options.grant.mac,
      descriptor.stream_id,
      descriptor.direction,
      descriptor.base_nonce,
    ].join(":");
    if (this.opened.has(key)) throw new Error("capability stream descriptor was already opened");
    if (this.opened.size >= CAPABILITY_STREAM_GUARD_CAPACITY) {
      throw new Error("capability stream guard is at capacity");
    }
    this.opened.add(key);
    return new CapabilityStreamDecoder(options.grant, descriptor, options.sharedSecret);
  }

  get size(): number {
    return this.opened.size;
  }
}

export function parseCapabilityStreamDescriptor(value: unknown): CapabilityStreamDescriptorV1 {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new Error("capability stream descriptor must be an object");
  }
  const body = value as Record<string, unknown>;
  const actual = Object.keys(body).sort();
  const wanted = ["base_nonce", "direction", "stream_id", "suite", "version"];
  if (actual.length !== wanted.length || actual.some((key, index) => key !== wanted[index])) {
    throw new Error("capability stream descriptor contains forbidden fields");
  }
  if (
    body.version !== CAPABILITY_STREAM_VERSION ||
    body.suite !== CAPABILITY_STREAM_SUITE ||
    typeof body.stream_id !== "string" ||
    !/^[A-Za-z0-9._:-]{1,128}$/.test(body.stream_id) ||
    // an explicit type gate, replacing a String(...) coercion that let a
    // wrapper holding a valid nonce validate and then survive into the
    // returned descriptor. decodeBase64URL below happens to reject every
    // non-string form today, but only incidentally ("not iterable", a strict
    // !== type mismatch), so no test can isolate this line. It stays because
    // that is someone else's implementation detail, not a contract.
    typeof body.base_nonce !== "string" ||
    (body.direction !== "machine-to-device" && body.direction !== "device-to-machine")
  ) {
    throw new Error("invalid capability stream descriptor");
  }
  decodeBase64URL(body.base_nonce, CAPABILITY_STREAM_BASE_NONCE_BYTES);
  // a canonical copy, so the returned value carries only validated fields and
  // no getters or extra prototype from the caller's object.
  return {
    version: CAPABILITY_STREAM_VERSION,
    suite: CAPABILITY_STREAM_SUITE,
    stream_id: body.stream_id,
    direction: body.direction,
    base_nonce: body.base_nonce,
  };
}

function frame(sequence: number, final: boolean, ciphertext: Uint8Array): Uint8Array {
  const output = new Uint8Array(FRAME_HEADER_BYTES + ciphertext.byteLength);
  output[0] = CAPABILITY_STREAM_VERSION;
  output[1] = final ? FLAG_FINAL : 0;
  writeUint64(output, 2, sequence);
  output.set(ciphertext, FRAME_HEADER_BYTES);
  return output;
}

function unframe(input: Uint8Array): {
  readonly sequence: number;
  readonly final: boolean;
  readonly ciphertext: Uint8Array;
} {
  // 16 = the Poly1305 tag on an empty chunk; anything shorter is not a frame.
  if (input.byteLength < FRAME_HEADER_BYTES + 16) throw new Error("capability stream frame is truncated");
  if (input[0] !== CAPABILITY_STREAM_VERSION) throw new Error("unsupported capability stream frame");
  if ((input[1] & ~FLAG_FINAL) !== 0) throw new Error("capability stream frame has unknown flags");
  const ciphertext = input.subarray(FRAME_HEADER_BYTES);
  if (ciphertext.byteLength > CAPABILITY_STREAM_MAX_CHUNK_BYTES + 16) {
    throw new Error("capability stream chunk is too large");
  }
  return {
    sequence: readUint64(input, 2),
    final: (input[1] & FLAG_FINAL) !== 0,
    ciphertext,
  };
}

function chunkNonce(baseNonce: Uint8Array, sequence: number): Uint8Array {
  const nonce = new Uint8Array(24);
  nonce.set(baseNonce, 0);
  writeUint64(nonce, CAPABILITY_STREAM_BASE_NONCE_BYTES, sequence);
  return nonce;
}

function chunkAssociatedData(
  grant: CapabilityGrantV1,
  descriptor: CapabilityStreamDescriptorV1,
  sequence: number,
  final: boolean,
): Uint8Array {
  return encodeProtocolContext("agentbus-capability-stream-chunk-v1", [
    grant.network_id,
    grant.epoch,
    grant.grant_id,
    grant.machine_id,
    descriptor.stream_id,
    descriptor.direction,
    sequence,
    final ? 1 : 0,
  ]);
}

function writeUint64(bytes: Uint8Array, offset: number, value: number): void {
  if (!Number.isSafeInteger(value) || value < 0) {
    throw new Error("capability stream sequence must be a non-negative safe integer");
  }
  let remaining = value;
  for (let index = 7; index >= 0; index--) {
    bytes[offset + index] = remaining % 256;
    remaining = Math.floor(remaining / 256);
  }
}

function readUint64(bytes: Uint8Array, offset: number): number {
  let value = 0;
  for (let index = 0; index < 8; index++) {
    value = value * 256 + bytes[offset + index];
    if (!Number.isSafeInteger(value)) throw new Error("capability stream sequence is out of range");
  }
  return value;
}
