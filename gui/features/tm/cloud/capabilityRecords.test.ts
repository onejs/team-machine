import { expect, test } from "bun:test";

import {
  CAPABILITY_MAX_RECORD_BYTES,
  CAPABILITY_MIN_RECORD_BYTES,
  CapabilityRecordReader,
  concat,
  encodeRecord,
} from "./capabilityRecords";

const frameOf = (size: number, fill: number) => new Uint8Array(size).fill(fill);

test("records round-trip whatever the transport chunking is", () => {
  // the bug this layer exists for: concatenated frames with no length prefix
  // cannot be split, so anything over one chunk failed outright.
  const frames = [frameOf(26, 1), frameOf(27, 2), frameOf(5000, 3)];
  const wire = concat(frames.map(encodeRecord));

  for (const chunkSize of [1, 3, 7, 64, 4096, wire.byteLength]) {
    const reader = new CapabilityRecordReader();
    const out: Uint8Array[] = [];
    for (let offset = 0; offset < wire.byteLength; offset += chunkSize) {
      out.push(...reader.push(wire.slice(offset, offset + chunkSize)));
    }
    reader.finish();
    expect(out.map((frame) => frame.byteLength)).toEqual([26, 27, 5000]);
    expect(out[2][4999]).toBe(3);
  }
});

test("a frame split across chunk boundaries reassembles", () => {
  const frame = frameOf(1000, 7);
  const wire = encodeRecord(frame);
  const reader = new CapabilityRecordReader();

  // split mid-length-prefix, then mid-body
  expect(reader.push(wire.slice(0, 2))).toHaveLength(0);
  expect(reader.push(wire.slice(2, 300))).toHaveLength(0);
  const out = reader.push(wire.slice(300));
  expect(out).toHaveLength(1);
  expect(out[0]).toEqual(frame);
  reader.finish();
});

test("records below the smallest authenticated frame are refused", () => {
  for (const length of [0, 1, 10, CAPABILITY_MIN_RECORD_BYTES - 1]) {
    expect(() => encodeRecord(frameOf(length, 0))).toThrow(/frame bounds/);
    const wire = new Uint8Array(4 + length);
    wire[0] = (length >>> 24) & 0xff;
    wire[1] = (length >>> 16) & 0xff;
    wire[2] = (length >>> 8) & 0xff;
    wire[3] = length & 0xff;
    expect(() => new CapabilityRecordReader().push(wire)).toThrow(/frame bounds/);
  }
});

test("a record at the cap works and one over it is refused", () => {
  const atCap = frameOf(CAPABILITY_MAX_RECORD_BYTES, 9);
  const reader = new CapabilityRecordReader();
  expect(reader.push(encodeRecord(atCap))).toHaveLength(1);

  expect(() => encodeRecord(frameOf(CAPABILITY_MAX_RECORD_BYTES + 1, 9))).toThrow(/frame bounds/);
});

test("a hostile length prefix is refused before anything is buffered", () => {
  // a reader that waited for the declared bytes would allocate toward 4 GiB on
  // a four-byte lie.
  const reader = new CapabilityRecordReader();
  const lying = new Uint8Array(8);
  lying[0] = 0xff;
  lying[1] = 0xff;
  lying[2] = 0xff;
  lying[3] = 0xff;
  expect(() => reader.push(lying)).toThrow(/frame bounds/);
  expect(reader.pending).toBeLessThan(16);
});

test("a truncated record fails closed rather than yielding a short frame", () => {
  const wire = encodeRecord(frameOf(100, 4));
  const reader = new CapabilityRecordReader();
  expect(reader.push(wire.slice(0, 50))).toHaveLength(0);
  // the transport ends here, mid-record.
  expect(() => reader.finish()).toThrow(/ended mid-record/);
});

test("trailing bytes after a complete record are not silently dropped", () => {
  const reader = new CapabilityRecordReader();
  expect(reader.push(concat([encodeRecord(frameOf(26, 1)), new Uint8Array([0, 0])]))).toHaveLength(1);
  expect(() => reader.finish()).toThrow(/ended mid-record/);
});

test("a reader is permanently poisoned after any parse or finish failure", () => {
  const malformed = new Uint8Array([0, 0, 0, 1, 0]);
  const reader = new CapabilityRecordReader();
  expect(() => reader.push(malformed)).toThrow(/frame bounds/);
  expect(() => reader.push(encodeRecord(frameOf(26, 1)))).toThrow(/has failed/);
  expect(() => reader.finish()).toThrow(/has failed/);

  const truncated = new CapabilityRecordReader();
  expect(truncated.push(encodeRecord(frameOf(26, 2)).slice(0, 8))).toHaveLength(0);
  expect(() => truncated.finish()).toThrow(/mid-record/);
  expect(() => truncated.push(encodeRecord(frameOf(26, 3)))).toThrow(/has failed/);
});

test("partial-record progress cannot extend the absolute completion deadline", () => {
  let now = 1_000;
  const reader = new CapabilityRecordReader({ now: () => now, completionDeadlineMs: 10_000 });
  const wire = encodeRecord(frameOf(100, 7));
  expect(reader.push(wire.slice(0, 5))).toHaveLength(0);
  expect(reader.completionDeadlineAtMs).toBe(11_000);
  now = 10_999;
  expect(reader.push(wire.slice(5, 6))).toHaveLength(0);
  expect(reader.completionDeadlineAtMs).toBe(11_000);
  now = 11_000;
  expect(() => reader.push(wire.slice(6))).toThrow(/deadline expired/);
  expect(() => reader.push(wire)).toThrow(/has failed/);
});

test("a large transport chunk is consumed record by record", () => {
  const frames = Array.from({ length: 64 }, (_, index) => frameOf(26, index));
  const reader = new CapabilityRecordReader();
  const output = reader.push(concat(frames.map(encodeRecord)));
  expect(output).toHaveLength(64);
  expect(reader.pending).toBe(0);
});

test("progress on the length prefix does not extend the deadline either", () => {
  // the deadline starts at the first byte of a record. An earlier version
  // restarted it on every entry into the prefix branch, so a sender dribbling
  // the four prefix bytes could hold a slot open indefinitely.
  let now = 1_000;
  const reader = new CapabilityRecordReader({ now: () => now, completionDeadlineMs: 10_000 });
  const wire = encodeRecord(frameOf(30, 5));

  expect(reader.push(wire.slice(0, 1))).toHaveLength(0);
  expect(reader.completionDeadlineAtMs).toBe(11_000);
  now = 5_000;
  expect(reader.push(wire.slice(1, 2))).toHaveLength(0);
  // still measured from the FIRST byte, not the most recent one.
  expect(reader.completionDeadlineAtMs).toBe(11_000);
  now = 9_000;
  expect(reader.push(wire.slice(2, 4))).toHaveLength(0);
  expect(reader.completionDeadlineAtMs).toBe(11_000);

  now = 11_000;
  expect(() => reader.push(wire.slice(4))).toThrow(/deadline expired/);
});
