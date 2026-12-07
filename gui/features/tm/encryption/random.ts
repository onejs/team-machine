import type { RandomBytes } from "limesync/encryption";

export const encryptionRandomBytes: RandomBytes = (length) => {
  const crypto = globalThis.crypto;
  if (!crypto || typeof crypto.getRandomValues !== "function") {
    throw new Error("secure randomness is unavailable");
  }
  return crypto.getRandomValues(new Uint8Array(length));
};

// orez uses this unique id to name each streaming-field generation.
export const randomID = (): string => globalThis.crypto.randomUUID();
