const base64Alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const base64URLAlphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

const base64DecodeTable = new Int8Array(128).fill(-1);
const base64URLDecodeTable = new Int8Array(128).fill(-1);
for (let i = 0; i < 64; i++) {
  base64DecodeTable[base64Alphabet.charCodeAt(i)] = i;
  base64URLDecodeTable[base64URLAlphabet.charCodeAt(i)] = i;
}

const textEncoder = new TextEncoder();
const hasBuffer = typeof Buffer === "function" && typeof Buffer.from === "function";

function encodeWithAlphabet(bytes: Uint8Array, alphabet: string, pad: boolean): string {
  const len = bytes.length;
  if (len === 0) return "";
  const full = len - (len % 3);
  const parts: string[] = [];
  // build chunks without array spread so AOT JSC never hits appendIterable
  let chunk = "";
  for (let i = 0; i < full; i += 3) {
    const n = (bytes[i]! << 16) | (bytes[i + 1]! << 8) | bytes[i + 2]!;
    chunk +=
      alphabet[(n >>> 18) & 63]! +
      alphabet[(n >>> 12) & 63]! +
      alphabet[(n >>> 6) & 63]! +
      alphabet[n & 63]!;
    if (chunk.length >= 16384) {
      parts.push(chunk);
      chunk = "";
    }
  }
  const rem = len - full;
  if (rem === 1) {
    const a = bytes[full]!;
    chunk += alphabet[a >>> 2]! + alphabet[(a & 3) << 4]! + (pad ? "==" : "");
  } else if (rem === 2) {
    const a = bytes[full]!;
    const b = bytes[full + 1]!;
    chunk +=
      alphabet[a >>> 2]! +
      alphabet[((a & 3) << 4) | (b >>> 4)]! +
      alphabet[(b & 15) << 2]! +
      (pad ? "=" : "");
  }
  if (parts.length === 0) return chunk;
  if (chunk.length > 0) parts.push(chunk);
  return parts.join("");
}

export function encodeBase64(bytes: Uint8Array): string {
  if (bytes.length === 0) return "";
  if (hasBuffer) {
    return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString("base64");
  }
  return encodeWithAlphabet(bytes, base64Alphabet, true);
}

export function decodeBase64(value: string): Uint8Array {
  const len = value.length;
  if (len === 0) return new Uint8Array(0);
  if (len % 4 !== 0) throw new Error("invalid base64 value");

  let pad = 0;
  if (value.charCodeAt(len - 1) === 61) {
    pad = 1;
    if (value.charCodeAt(len - 2) === 61) pad = 2;
  }
  const dataLen = len - pad;
  const outLen = (len >>> 2) * 3 - pad;
  const out = new Uint8Array(outLen);
  let outPos = 0;
  const fullGroupsEnd = pad > 0 ? len - 4 : len;

  for (let i = 0; i < fullGroupsEnd; i += 4) {
    const c0 = value.charCodeAt(i);
    const c1 = value.charCodeAt(i + 1);
    const c2 = value.charCodeAt(i + 2);
    const c3 = value.charCodeAt(i + 3);
    if ((c0 | c1 | c2 | c3) > 127) throw new Error("invalid base64 value");
    const d0 = base64DecodeTable[c0]!;
    const d1 = base64DecodeTable[c1]!;
    const d2 = base64DecodeTable[c2]!;
    const d3 = base64DecodeTable[c3]!;
    if ((d0 | d1 | d2 | d3) < 0) throw new Error("invalid base64 value");
    const n = (d0 << 18) | (d1 << 12) | (d2 << 6) | d3;
    out[outPos++] = (n >>> 16) & 0xff;
    out[outPos++] = (n >>> 8) & 0xff;
    out[outPos++] = n & 0xff;
  }

  if (pad === 1) {
    const c0 = value.charCodeAt(dataLen - 3);
    const c1 = value.charCodeAt(dataLen - 2);
    const c2 = value.charCodeAt(dataLen - 1);
    if ((c0 | c1 | c2) > 127) throw new Error("invalid base64 value");
    const d0 = base64DecodeTable[c0]!;
    const d1 = base64DecodeTable[c1]!;
    const d2 = base64DecodeTable[c2]!;
    if ((d0 | d1 | d2) < 0) throw new Error("invalid base64 value");
    if ((d2 & 3) !== 0) throw new Error("non-canonical base64 value");
    out[outPos++] = (d0 << 2) | (d1 >>> 4);
    out[outPos++] = ((d1 & 15) << 4) | (d2 >>> 2);
  } else if (pad === 2) {
    const c0 = value.charCodeAt(dataLen - 2);
    const c1 = value.charCodeAt(dataLen - 1);
    if ((c0 | c1) > 127) throw new Error("invalid base64 value");
    const d0 = base64DecodeTable[c0]!;
    const d1 = base64DecodeTable[c1]!;
    if ((d0 | d1) < 0) throw new Error("invalid base64 value");
    if ((d1 & 15) !== 0) throw new Error("non-canonical base64 value");
    out[outPos++] = (d0 << 2) | (d1 >>> 4);
  }

  return out;
}

export function encodeBase64URL(bytes: Uint8Array): string {
  if (bytes.length === 0) return "";
  if (hasBuffer) {
    return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString("base64url");
  }
  return encodeWithAlphabet(bytes, base64URLAlphabet, false);
}

export function decodeBase64URL(value: string, expectedLength?: number): Uint8Array {
  const len = value.length;
  if (!len || len % 4 === 1) {
    throw new Error("invalid base64url value");
  }

  const rem = len & 3;
  const full = len - rem;
  const outLen = (full >>> 2) * 3 + (rem === 2 ? 1 : rem === 3 ? 2 : 0);
  const decoded = new Uint8Array(outLen);
  let outPos = 0;

  for (let i = 0; i < full; i += 4) {
    const c0 = value.charCodeAt(i);
    const c1 = value.charCodeAt(i + 1);
    const c2 = value.charCodeAt(i + 2);
    const c3 = value.charCodeAt(i + 3);
    if ((c0 | c1 | c2 | c3) > 127) throw new Error("invalid base64url value");
    const d0 = base64URLDecodeTable[c0]!;
    const d1 = base64URLDecodeTable[c1]!;
    const d2 = base64URLDecodeTable[c2]!;
    const d3 = base64URLDecodeTable[c3]!;
    if ((d0 | d1 | d2 | d3) < 0) throw new Error("invalid base64url value");
    const n = (d0 << 18) | (d1 << 12) | (d2 << 6) | d3;
    decoded[outPos++] = (n >>> 16) & 0xff;
    decoded[outPos++] = (n >>> 8) & 0xff;
    decoded[outPos++] = n & 0xff;
  }

  if (rem === 2) {
    const c0 = value.charCodeAt(full);
    const c1 = value.charCodeAt(full + 1);
    if ((c0 | c1) > 127) throw new Error("invalid base64url value");
    const d0 = base64URLDecodeTable[c0]!;
    const d1 = base64URLDecodeTable[c1]!;
    if ((d0 | d1) < 0) throw new Error("invalid base64url value");
    if ((d1 & 15) !== 0) throw new Error("non-canonical base64url value");
    decoded[outPos++] = (d0 << 2) | (d1 >>> 4);
  } else if (rem === 3) {
    const c0 = value.charCodeAt(full);
    const c1 = value.charCodeAt(full + 1);
    const c2 = value.charCodeAt(full + 2);
    if ((c0 | c1 | c2) > 127) throw new Error("invalid base64url value");
    const d0 = base64URLDecodeTable[c0]!;
    const d1 = base64URLDecodeTable[c1]!;
    const d2 = base64URLDecodeTable[c2]!;
    if ((d0 | d1 | d2) < 0) throw new Error("invalid base64url value");
    if ((d2 & 3) !== 0) throw new Error("non-canonical base64url value");
    decoded[outPos++] = (d0 << 2) | (d1 >>> 4);
    decoded[outPos++] = ((d1 & 15) << 4) | (d2 >>> 2);
  }

  if (expectedLength !== undefined && decoded.length !== expectedLength) {
    throw new Error(`expected ${expectedLength} bytes`);
  }
  return decoded;
}

export function encodeProtocolContext(
  domain: string,
  fields: readonly (string | number)[],
): Uint8Array {
  const parts = [textEncoder.encode(domain), ...fields.map(encodeProtocolField)];
  const length = parts.reduce((total, part) => total + 4 + part.length, 0);
  const output = new Uint8Array(length);
  let offset = 0;
  for (const part of parts) {
    writeUint32(output, offset, part.length);
    offset += 4;
    output.set(part, offset);
    offset += part.length;
  }
  return output;
}

function encodeProtocolField(value: string | number): Uint8Array {
  if (typeof value === "string") return textEncoder.encode(value);
  if (!Number.isSafeInteger(value) || value < 0) {
    throw new Error("protocol numbers must be non-negative safe integers");
  }
  const bytes = new Uint8Array(8);
  let remaining = value;
  for (let index = 7; index >= 0; index--) {
    bytes[index] = remaining % 256;
    remaining = Math.floor(remaining / 256);
  }
  return bytes;
}

function writeUint32(bytes: Uint8Array, offset: number, value: number) {
  bytes[offset] = (value >>> 24) & 0xff;
  bytes[offset + 1] = (value >>> 16) & 0xff;
  bytes[offset + 2] = (value >>> 8) & 0xff;
  bytes[offset + 3] = value & 0xff;
}
