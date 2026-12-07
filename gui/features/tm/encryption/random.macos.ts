import type { RandomBytes } from "limesync/encryption";

export const encryptionRandomBytes: RandomBytes = (length) => {
  const crypto = globalThis.crypto;
  if (!crypto || typeof crypto.getRandomValues !== "function") {
    throw new Error("the macOS secure-random host capability is unavailable");
  }
  return crypto.getRandomValues(new Uint8Array(length));
};

// A unique id, not a secret: orez names each streaming-field generation with
// one. The macOS runtime may have no crypto global, so this does not call
// crypto.randomUUID().
//
// Math.random is the right source *here* and only here: a generation id needs to
// be unique, never unpredictable. Anything that does need unpredictability goes
// through encryptionRandomBytes above, which keeps throwing loudly rather than
// quietly handing back a guessable value.
export const randomID = (): string => {
  const hex = "0123456789abcdef";
  let out = "";
  for (let i = 0; i < 36; i++) {
    if (i === 8 || i === 13 || i === 18 || i === 23) out += "-";
    else if (i === 14) out += "4";
    else if (i === 19) out += hex[(Math.floor(Math.random() * 16) & 0x3) | 0x8];
    else out += hex[Math.floor(Math.random() * 16)];
  }
  return out;
};
