import { xchacha20poly1305 } from "@noble/ciphers/chacha.js";
import { hkdf } from "@noble/hashes/hkdf.js";
import { sha256 } from "@noble/hashes/sha2.js";

import {
  CLOUD_COMMAND_SUITE,
  cloudCommandPayloadMaxBytes,
  parseCloudCommandEnvelope,
  parseCloudCommandResultEnvelope,
  type CloudCommandEnvelopeV1,
  type CloudCommandKind,
  type CloudCommandResultEnvelopeV1,
} from "../cloud/controlProtocol";
import { decodeBase64URL, encodeBase64URL, encodeProtocolContext } from "./encoding";

export type CloudCommandJSON =
  | null
  | boolean
  | number
  | string
  | readonly CloudCommandJSON[]
  | { readonly [key: string]: CloudCommandJSON };

export const CLOUD_COMMAND_MAX_LIFETIME_MS = 24 * 60 * 60 * 1000;
export const CLOUD_COMMAND_CLOCK_SKEW_MS = 60 * 1000;

export function encryptCloudCommand(options: {
  readonly networkID: string;
  readonly epoch: number;
  readonly contentKey: Uint8Array;
  readonly issuedAtMs: number;
  readonly lifetimeMs: number;
  readonly commandID: string;
  readonly requestingDeviceID: string;
  readonly machineID: string;
  readonly sessionID: string | null;
  readonly kind: CloudCommandKind;
  readonly payload: CloudCommandJSON;
  readonly randomBytes: (length: number) => Uint8Array;
}): CloudCommandEnvelopeV1 {
  if (options.contentKey.byteLength !== 32) throw new Error("network content key must be 32 bytes");
  if (!Number.isSafeInteger(options.issuedAtMs) || options.issuedAtMs <= 0) {
    throw new Error("cloud command issued_at_ms must be a positive integer");
  }
  if (
    !Number.isSafeInteger(options.lifetimeMs) ||
    options.lifetimeMs <= 0 ||
    options.lifetimeMs > CLOUD_COMMAND_MAX_LIFETIME_MS ||
    options.issuedAtMs > Number.MAX_SAFE_INTEGER - options.lifetimeMs
  ) {
    throw new Error("cloud command lifetime is out of range");
  }
  assertCommandJSON(options.payload);
  const plaintext = new TextEncoder().encode(JSON.stringify(options.payload));
  if (plaintext.byteLength > cloudCommandPayloadMaxBytes(options.kind)) throw new Error("cloud command payload is too large");
  const nonce = options.randomBytes(24);
  if (nonce.byteLength !== 24) throw new Error("secure random source returned the wrong length");
  const context = {
    version: 1 as const,
    suite: CLOUD_COMMAND_SUITE,
    network_id: options.networkID,
    epoch: options.epoch,
    issued_at_ms: options.issuedAtMs,
    expires_at_ms: options.issuedAtMs + options.lifetimeMs,
    command_id: options.commandID,
    requesting_device_id: options.requestingDeviceID,
    machine_id: options.machineID,
    session_id: options.sessionID,
    kind: options.kind,
  };
  const ciphertext = xchacha20poly1305(
    deriveCommandKey(options.contentKey, options.networkID),
    nonce,
    commandAssociatedData(context),
  ).encrypt(plaintext);
  return parseCloudCommandEnvelope({
    ...context,
    nonce: encodeBase64URL(nonce),
    ciphertext: encodeBase64URL(ciphertext),
  });
}

export function decryptCloudCommand(options: {
  readonly envelope: CloudCommandEnvelopeV1;
  readonly contentKey: Uint8Array;
}): CloudCommandJSON {
  const envelope = parseCloudCommandEnvelope(options.envelope);
  if (options.contentKey.byteLength !== 32) throw new Error("network content key must be 32 bytes");
  const plaintext = xchacha20poly1305(
    deriveCommandKey(options.contentKey, envelope.network_id),
    decodeBase64URL(envelope.nonce, 24),
    commandAssociatedData(envelope),
  ).decrypt(decodeBase64URL(envelope.ciphertext));
  let value: unknown;
  try {
    value = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(plaintext));
  } catch {
    throw new Error("cloud command plaintext is not valid JSON");
  }
  assertCommandJSON(value);
  return value;
}

export function encryptCloudCommandResult(options: {
  readonly networkID: string;
  readonly epoch: number;
  readonly contentKey: Uint8Array;
  readonly commandID: string;
  readonly machineID: string;
  readonly recipientDeviceID: string;
  readonly payload: CloudCommandJSON;
  readonly randomBytes: (length: number) => Uint8Array;
}): CloudCommandResultEnvelopeV1 {
  if (options.contentKey.byteLength !== 32) throw new Error("network content key must be 32 bytes");
  assertCommandJSON(options.payload);
  const plaintext = new TextEncoder().encode(JSON.stringify(options.payload));
  if (plaintext.byteLength > 262_144) throw new Error("cloud command result is too large");
  const nonce = options.randomBytes(24);
  if (nonce.byteLength !== 24) throw new Error("secure random source returned the wrong length");
  const context = {
    version: 1 as const,
    suite: CLOUD_COMMAND_SUITE,
    network_id: options.networkID,
    epoch: options.epoch,
    command_id: options.commandID,
    machine_id: options.machineID,
    recipient_device_id: options.recipientDeviceID,
  };
  const ciphertext = xchacha20poly1305(
    deriveCommandResultKey(options.contentKey, options.networkID),
    nonce,
    commandResultAssociatedData(context),
  ).encrypt(plaintext);
  return parseCloudCommandResultEnvelope({
    ...context,
    nonce: encodeBase64URL(nonce),
    ciphertext: encodeBase64URL(ciphertext),
  });
}

export function decryptCloudCommandResult(options: {
  readonly envelope: CloudCommandResultEnvelopeV1;
  readonly contentKey: Uint8Array;
}): CloudCommandJSON {
  const envelope = parseCloudCommandResultEnvelope(options.envelope);
  if (options.contentKey.byteLength !== 32) throw new Error("network content key must be 32 bytes");
  const plaintext = xchacha20poly1305(
    deriveCommandResultKey(options.contentKey, envelope.network_id),
    decodeBase64URL(envelope.nonce, 24),
    commandResultAssociatedData(envelope),
  ).decrypt(decodeBase64URL(envelope.ciphertext));
  let value: unknown;
  try {
    value = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(plaintext));
  } catch {
    throw new Error("cloud command result is not valid JSON");
  }
  assertCommandJSON(value);
  return value;
}

function deriveCommandKey(contentKey: Uint8Array, networkID: string) {
  return hkdf(
    sha256,
    contentKey,
    encodeProtocolContext("agentbus-command-key-salt-v1", [networkID]),
    encodeProtocolContext("agentbus-command-key-info-v1", []),
    32,
  );
}

function deriveCommandResultKey(contentKey: Uint8Array, networkID: string) {
  return hkdf(
    sha256,
    contentKey,
    encodeProtocolContext("agentbus-command-result-key-salt-v1", [networkID]),
    encodeProtocolContext("agentbus-command-result-key-info-v1", []),
    32,
  );
}

function commandAssociatedData(command: {
  readonly network_id: string;
  readonly epoch: number;
  readonly issued_at_ms: number;
  readonly expires_at_ms: number;
  readonly command_id: string;
  readonly requesting_device_id: string;
  readonly machine_id: string;
  readonly session_id: string | null;
  readonly kind: CloudCommandKind;
}) {
  return encodeProtocolContext("agentbus-command-envelope-v1", [
    command.network_id,
    command.epoch,
    command.issued_at_ms,
    command.expires_at_ms,
    command.command_id,
    command.requesting_device_id,
    command.machine_id,
    command.session_id ?? "",
    command.kind,
  ]);
}

function commandResultAssociatedData(result: {
  readonly network_id: string;
  readonly epoch: number;
  readonly command_id: string;
  readonly machine_id: string;
  readonly recipient_device_id: string;
}) {
  return encodeProtocolContext("agentbus-command-result-envelope-v1", [
    result.network_id,
    result.epoch,
    result.command_id,
    result.machine_id,
    result.recipient_device_id,
  ]);
}

function assertCommandJSON(
  value: unknown,
  parents = new WeakSet<object>(),
): asserts value is CloudCommandJSON {
  if (
    value === null ||
    typeof value === "boolean" ||
    typeof value === "string" ||
    (typeof value === "number" && Number.isFinite(value))
  ) {
    return;
  }
  if (Array.isArray(value)) {
    if (parents.has(value)) throw new Error("cloud command payload contains a cycle");
    parents.add(value);
    for (const entry of value) assertCommandJSON(entry, parents);
    parents.delete(value);
    return;
  }
  if (typeof value === "object") {
    const prototype = Object.getPrototypeOf(value);
    if (prototype !== Object.prototype && prototype !== null) {
      throw new Error("cloud command payload is not a plain JSON object");
    }
    if (parents.has(value)) throw new Error("cloud command payload contains a cycle");
    parents.add(value);
    for (const entry of Object.values(value)) assertCommandJSON(entry, parents);
    parents.delete(value);
    return;
  }
  throw new Error("cloud command payload is not JSON");
}
