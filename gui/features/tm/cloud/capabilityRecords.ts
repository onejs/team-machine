import { CAPABILITY_STREAM_MAX_CHUNK_BYTES } from "./streamFraming";

// Record layer, specified in plans/direct-data-plane-wire.md.
//
// A capability stream frame carries no length, so a reader handed two
// concatenated frames cannot find the boundary. That is why an earlier version
// of the response path failed on anything over one chunk: it concatenated
// frames and the far end had no way to split them.
//
//   record := uint32be length | frame[length]
//
// The explicit boundary is what makes transport chunking irrelevant. A frame
// split across TCP reads or WebSocket messages reassembles correctly, because
// the reader knows exactly how many bytes it is waiting for.

const LENGTH_BYTES = 4;
/** Floor on a declared record length: the frame header plus an empty Poly1305 payload. */
export const CAPABILITY_MIN_RECORD_BYTES = 10 + 16;
/** Bytes added on the wire around each plaintext chunk. */
export const CAPABILITY_RECORD_OVERHEAD_BYTES = LENGTH_BYTES + CAPABILITY_MIN_RECORD_BYTES;
/** Ceiling on a declared record length: one max chunk plus its Poly1305 tag and frame header. */
export const CAPABILITY_MAX_RECORD_BYTES = CAPABILITY_STREAM_MAX_CHUNK_BYTES + 16 + 10;

export function encodeRecord(frame: Uint8Array): Uint8Array<ArrayBuffer> {
  if (
    frame.byteLength < CAPABILITY_MIN_RECORD_BYTES ||
    frame.byteLength > CAPABILITY_MAX_RECORD_BYTES
  ) {
    throw new Error("capability record length is outside the allowed frame bounds");
  }
  const record = new Uint8Array(LENGTH_BYTES + frame.byteLength);
  writeUint32(record, 0, frame.byteLength);
  record.set(frame, LENGTH_BYTES);
  return record;
}

/**
 * Incremental reader.
 *
 * Fed arbitrary transport chunks, it yields whole frames. A declared length
 * over the cap is refused before anything is buffered, so a hostile length
 * prefix cannot make the reader allocate arbitrary memory.
 */
export class CapabilityRecordReader {
  private readonly prefix = new Uint8Array(LENGTH_BYTES);
  private prefixLength = 0;
  private frame: Uint8Array | undefined;
  private frameLength = 0;
  private failed = false;
  private recordStartedAtMs: number | undefined;

  constructor(
    private readonly options: {
      readonly now: () => number;
      readonly completionDeadlineMs: number;
    } = { now: Date.now, completionDeadlineMs: 10_000 },
  ) {
    if (
      !Number.isSafeInteger(options.completionDeadlineMs) ||
      options.completionDeadlineMs <= 0
    ) {
      throw new Error("invalid capability record completion deadline");
    }
  }

  push(chunk: Uint8Array): Uint8Array[] {
    this.assertUsable();
    try {
      this.assertWithinDeadline();
      const frames: Uint8Array[] = [];
      let offset = 0;
      while (offset < chunk.byteLength) {
        if (!this.frame) {
          if (this.prefixLength === 0) this.recordStartedAtMs = this.options.now();
          const prefixBytes = Math.min(LENGTH_BYTES - this.prefixLength, chunk.byteLength - offset);
          this.prefix.set(chunk.subarray(offset, offset + prefixBytes), this.prefixLength);
          this.prefixLength += prefixBytes;
          offset += prefixBytes;
          if (this.prefixLength < LENGTH_BYTES) continue;

          const length = readUint32(this.prefix, 0);
          if (length < CAPABILITY_MIN_RECORD_BYTES || length > CAPABILITY_MAX_RECORD_BYTES) {
            throw new Error("capability record length is outside the allowed frame bounds");
          }
          this.frame = new Uint8Array(length);
          this.frameLength = 0;
        }

        const frameBytes = Math.min(
          this.frame.byteLength - this.frameLength,
          chunk.byteLength - offset,
        );
        this.frame.set(chunk.subarray(offset, offset + frameBytes), this.frameLength);
        this.frameLength += frameBytes;
        offset += frameBytes;
        if (this.frameLength === this.frame.byteLength) {
          frames.push(this.frame);
          this.frame = undefined;
          this.frameLength = 0;
          this.prefixLength = 0;
          this.recordStartedAtMs = undefined;
        }
      }
      this.assertWithinDeadline();
      return frames;
    } catch (error) {
      this.failed = true;
      throw error;
    }
  }

  /** Throws if bytes remain that never formed a whole record. */
  finish(): void {
    this.assertUsable();
    this.assertWithinDeadline();
    if (this.prefixLength > 0 || this.frame) {
      this.failed = true;
      throw new Error("capability record stream ended mid-record");
    }
  }

  get pending(): number {
    return this.prefixLength + this.frameLength;
  }

  get completionDeadlineAtMs(): number | undefined {
    return this.recordStartedAtMs === undefined
      ? undefined
      : this.recordStartedAtMs + this.options.completionDeadlineMs;
  }

  private assertUsable(): void {
    if (this.failed) throw new Error("capability record stream has failed");
  }

  private assertWithinDeadline(): void {
    const deadline = this.completionDeadlineAtMs;
    if (deadline !== undefined && this.options.now() >= deadline) {
      this.failed = true;
      throw new Error("capability record completion deadline expired");
    }
  }
}

export function concat(chunks: readonly Uint8Array[]): Uint8Array {
  const total = chunks.reduce((sum, chunk) => sum + chunk.byteLength, 0);
  const output = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    output.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return output;
}

function writeUint32(bytes: Uint8Array, offset: number, value: number): void {
  bytes[offset] = (value >>> 24) & 0xff;
  bytes[offset + 1] = (value >>> 16) & 0xff;
  bytes[offset + 2] = (value >>> 8) & 0xff;
  bytes[offset + 3] = value & 0xff;
}

function readUint32(bytes: Uint8Array, offset: number): number {
  return (
    bytes[offset] * 0x1000000 +
    ((bytes[offset + 1] << 16) | (bytes[offset + 2] << 8) | bytes[offset + 3])
  );
}
