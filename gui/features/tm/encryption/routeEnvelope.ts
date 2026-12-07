import { xchacha20poly1305 } from "@noble/ciphers/chacha.js";
import { hkdf } from "@noble/hashes/hkdf.js";
import { sha256 } from "@noble/hashes/sha2.js";

import { decodeBase64URL, encodeBase64URL, encodeProtocolContext } from "./encoding";

/**
 * `cloud_machine_route` carries the owner's real tunnel hostname and tailnet
 * addresses, so they are sealed before the heartbeat leaves the machine and
 * opened again by an enrolled client. Cloudflare keeps routing on `machine_id`,
 * which it already has, and never sees an address.
 *
 * This is an application-layer envelope rather than an encrypted column because
 * the column codec only rewrites mutations registered in the manifest's
 * `rowMutations`, and the only format it accepts is `orez-row-batch-v1`. The
 * heartbeat is a separate mutator taking a lease, so the codec never touches
 * it. Marking these columns `encrypted` instead makes the edge serve plaintext
 * into a column the client expects to be sealed, and the client then rejects
 * the whole sync payload rather than just the route.
 */
export const CLOUD_ROUTE_ENVELOPE_PREFIX = "agentbus-r1";

/** Which slot an envelope belongs in, bound into the associated data. */
export type CloudRouteField = "tunnel" | "tailscale";

export type CloudRouteEnvelopeParts = {
  readonly epoch: number;
  readonly nonce: Uint8Array;
  readonly ciphertext: Uint8Array;
};

export function isCloudRouteEnvelope(value: unknown): value is string {
  if (typeof value !== "string") return false;
  try {
    parseCloudRouteEnvelope(value);
    return true;
  } catch {
    return false;
  }
}

export function parseCloudRouteEnvelope(value: unknown): CloudRouteEnvelopeParts {
  if (typeof value !== "string") throw new Error("cloud route envelope must be a string");
  const parts = value.split(".");
  if (parts.length !== 4 || parts[0] !== CLOUD_ROUTE_ENVELOPE_PREFIX) {
    throw new Error("cloud route envelope is malformed");
  }
  if (!/^[1-9][0-9]{0,14}$/.test(parts[1])) {
    throw new Error("cloud route envelope has an invalid epoch");
  }
  const epoch = Number(parts[1]);
  if (!Number.isSafeInteger(epoch)) throw new Error("cloud route envelope has an invalid epoch");
  return {
    epoch,
    nonce: decodeBase64URL(parts[2], 24),
    ciphertext: decodeBase64URL(parts[3]),
  };
}

/** The key epoch an envelope needs, so a caller can hydrate before opening it. */
export function cloudRouteEnvelopeEpoch(value: unknown): number {
  return parseCloudRouteEnvelope(value).epoch;
}

export function encryptCloudRouteOrigin(options: {
  readonly networkID: string;
  readonly machineID: string;
  readonly epoch: number;
  readonly contentKey: Uint8Array;
  readonly field: CloudRouteField;
  readonly index: number;
  readonly origin: string;
  readonly randomBytes: (length: number) => Uint8Array;
}): string {
  assertEpoch(options.epoch);
  if (options.contentKey.byteLength !== 32) throw new Error("network content key must be 32 bytes");
  if (!options.origin) throw new Error("cloud route origin must not be empty");
  if (options.origin.length > 2048) throw new Error("cloud route origin is too long");
  const nonce = options.randomBytes(24);
  if (nonce.byteLength !== 24) throw new Error("secure random source returned the wrong length");
  const ciphertext = xchacha20poly1305(
    deriveRouteKey(options.contentKey, options.networkID),
    nonce,
    routeAssociatedData(options),
  ).encrypt(new TextEncoder().encode(options.origin));
  return [
    CLOUD_ROUTE_ENVELOPE_PREFIX,
    String(options.epoch),
    encodeBase64URL(nonce),
    encodeBase64URL(ciphertext),
  ].join(".");
}

export function decryptCloudRouteOrigin(options: {
  readonly networkID: string;
  readonly machineID: string;
  readonly contentKey: Uint8Array;
  readonly field: CloudRouteField;
  readonly index: number;
  readonly envelope: string;
}): string {
  if (options.contentKey.byteLength !== 32) throw new Error("network content key must be 32 bytes");
  const parts = parseCloudRouteEnvelope(options.envelope);
  const plaintext = xchacha20poly1305(
    deriveRouteKey(options.contentKey, options.networkID),
    parts.nonce,
    routeAssociatedData({ ...options, epoch: parts.epoch }),
  ).decrypt(parts.ciphertext);
  return new TextDecoder("utf-8", { fatal: true }).decode(plaintext);
}

function deriveRouteKey(contentKey: Uint8Array, networkID: string) {
  return hkdf(
    sha256,
    contentKey,
    encodeProtocolContext("agentbus-route-key-salt-v1", [networkID]),
    encodeProtocolContext("agentbus-route-key-info-v1", []),
    32,
  );
}

// binds the network, the machine, the slot, and the position, so an envelope
// cannot be replayed into another machine's row, into the other origin field,
// or moved within the tailscale list.
function routeAssociatedData(context: {
  readonly networkID: string;
  readonly machineID: string;
  readonly epoch: number;
  readonly field: CloudRouteField;
  readonly index: number;
}) {
  assertEpoch(context.epoch);
  if (!Number.isSafeInteger(context.index) || context.index < 0) {
    throw new Error("cloud route index must be a non-negative integer");
  }
  return encodeProtocolContext("agentbus-route-envelope-v1", [
    context.networkID,
    context.machineID,
    context.field,
    context.index,
    context.epoch,
  ]);
}

function assertEpoch(epoch: number) {
  if (!Number.isSafeInteger(epoch) || epoch <= 0) {
    throw new Error("cloud route envelope epoch must be a positive integer");
  }
}
