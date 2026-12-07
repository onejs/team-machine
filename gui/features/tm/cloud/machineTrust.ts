import type { CloudSessionRouteDescriptorV1 } from "./controlProtocol";
import { decodeBase64URL } from "../encryption/encoding";
import { fingerprintPublicKey } from "../encryption/fingerprint";

export type PinnedMachineEncryptionKeyV1 = {
  readonly version: 1;
  readonly machine_id: string;
  readonly public_key: string;
  readonly key_fingerprint: string;
};

export function parsePinnedMachineEncryptionKey(value: unknown): PinnedMachineEncryptionKeyV1 {
  if (!isRecord(value)) throw new Error("pinned machine encryption key must be an object");
  const keys = Object.keys(value).sort();
  if (keys.join(",") !== "key_fingerprint,machine_id,public_key,version") {
    throw new Error("pinned machine encryption key contains unknown or missing fields");
  }
  const version = value.version;
  const machineID = value.machine_id;
  const encodedPublicKey = value.public_key;
  const keyFingerprint = value.key_fingerprint;
  if (
    version !== 1 ||
    typeof machineID !== "string" ||
    !/^[A-Za-z0-9._:-]{1,128}$/.test(machineID) ||
    typeof encodedPublicKey !== "string" ||
    typeof keyFingerprint !== "string"
  ) {
    throw new Error("invalid pinned machine encryption key");
  }
  const publicKey = decodeBase64URL(encodedPublicKey, 32);
  if (fingerprintPublicKey(publicKey) !== keyFingerprint) {
    throw new Error("pinned machine encryption key fingerprint mismatch");
  }
  return {
    version: 1,
    machine_id: machineID,
    public_key: encodedPublicKey,
    key_fingerprint: keyFingerprint,
  };
}

export function verifyPinnedMachineRoute<
  Route extends Pick<
    CloudSessionRouteDescriptorV1,
    "machine_id" | "machine_public_key" | "encryption_key_fingerprint"
  >,
>(
  route: Route,
  pinnedValue: unknown,
): Uint8Array {
  const pinned = parsePinnedMachineEncryptionKey(pinnedValue);
  if (
    route.machine_id !== pinned.machine_id ||
    route.machine_public_key !== pinned.public_key ||
    route.encryption_key_fingerprint !== pinned.key_fingerprint
  ) {
    throw new Error("cloud route machine encryption key does not match trusted pairing");
  }
  return decodeBase64URL(pinned.public_key, 32);
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}
