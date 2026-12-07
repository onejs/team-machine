import { sha256 } from "@noble/hashes/sha2.js";
import { encodeBase64URL } from "./encoding";

export function fingerprintPublicKey(publicKey: Uint8Array): string {
  if (publicKey.length !== 32) throw new Error("X25519 public key must be 32 bytes");
  return encodeBase64URL(sha256(publicKey));
}
