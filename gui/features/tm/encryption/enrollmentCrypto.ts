import { hmac } from "@noble/hashes/hmac.js";
import { sha256 } from "@noble/hashes/sha2.js";
import {
  generateX25519KeyPair,
  unwrapContentKey,
  wrapContentKey,
  type RandomBytes,
} from "limesync/encryption";
import type { DeviceKeyMaterialV1 } from "./deviceKeyStoreContract";
import { decodeBase64URL, encodeBase64URL } from "./encoding";
import { fingerprintPublicKey } from "./fingerprint";
export { fingerprintPublicKey };
import {
  CONTENT_KEY_WRAP_SUITE,
  POSSESSION_PROOF_ALGORITHM,
  X25519_ALGORITHM,
  contentKeyWrapAssociatedData,
  contentKeyWrapInfo,
  possessionAcknowledgementContext,
  type EncryptionEnrollmentStatusV1,
  type PairEncryptionEnrollmentRecordV1,
  type PossessionAcknowledgementV1,
  type WrappedContentKeyV1,
  type X25519RecipientV1,
} from "./protocol";

export function generateDeviceKeyMaterial(options: {
  readonly deviceID: string;
  readonly randomBytes: RandomBytes;
  readonly createdAtMs: number;
}): DeviceKeyMaterialV1 {
  if (!options.deviceID) throw new Error("device id is required");
  const keyPair = generateX25519KeyPair(options.randomBytes);
  return {
    version: 1,
    algorithm: X25519_ALGORITHM,
    deviceID: options.deviceID,
    keyFingerprint: fingerprintPublicKey(keyPair.publicKey),
    publicKey: keyPair.publicKey.slice(),
    privateKey: keyPair.privateKey.slice(),
    createdAtMs: options.createdAtMs,
  };
}

export function publicRecipient(key: DeviceKeyMaterialV1): X25519RecipientV1 {
  const keyFingerprint = fingerprintPublicKey(key.publicKey);
  if (keyFingerprint !== key.keyFingerprint) {
    throw new Error("stored X25519 key fingerprint does not match its public key");
  }
  return {
    version: 1,
    algorithm: X25519_ALGORITHM,
    public_key: encodeBase64URL(key.publicKey),
    key_fingerprint: keyFingerprint,
  };
}

export function enrollmentStatusFromPairRecord(options: {
  readonly networkID: string;
  readonly deviceID: string;
  readonly record: PairEncryptionEnrollmentRecordV1;
}): EncryptionEnrollmentStatusV1 {
  const { record } = options;
  if (
    record.version !== 1 ||
    record.algorithm !== X25519_ALGORITHM ||
    !record.request_id ||
    !options.networkID ||
    !options.deviceID
  ) {
    throw new Error("invalid pairing encryption enrollment record");
  }
  const publicKey = decodeBase64URL(record.public_key, 32);
  const recipient = {
    version: 1 as const,
    algorithm: X25519_ALGORITHM,
    public_key: record.public_key,
    key_fingerprint: fingerprintPublicKey(publicKey),
  };
  if (record.state === "pending") {
    return {
      version: 1,
      network_id: options.networkID,
      enrollment_request_id: record.request_id,
      recipient_device_id: options.deviceID,
      recipient,
      current_epoch: record.current_epoch,
      wrapped_epochs: [],
      acknowledged_epochs: [],
      state: "pending",
    };
  }
  if (record.state !== "active" || record.current_epoch === null) {
    throw new Error("invalid active pairing encryption enrollment record");
  }
  return {
    version: 1,
    network_id: options.networkID,
    enrollment_request_id: record.request_id,
    recipient_device_id: options.deviceID,
    recipient,
    current_epoch: record.current_epoch,
    wrapped_epochs: [record.current_epoch],
    acknowledged_epochs: [record.current_epoch],
    state: "active",
  };
}

export function unwrapEnrollmentContentKey(options: {
  readonly key: DeviceKeyMaterialV1;
  readonly wrap: WrappedContentKeyV1;
}): Uint8Array {
  const { key, wrap } = options;
  if (wrap.version !== 1 || wrap.suite !== CONTENT_KEY_WRAP_SUITE) {
    throw new Error("unsupported wrapped content key");
  }
  if (wrap.recipient_device_id !== key.deviceID) {
    throw new Error("wrapped content key recipient device mismatch");
  }
  if (wrap.recipient_key_fingerprint !== key.keyFingerprint) {
    throw new Error("wrapped content key recipient key mismatch");
  }

  return unwrapContentKey({
    recipientPrivateKey: key.privateKey,
    encapsulatedKey: decodeBase64URL(wrap.encapsulated_key, 32),
    ciphertext: decodeBase64URL(wrap.ciphertext),
    info: contentKeyWrapInfo(),
    associatedData: contentKeyWrapAssociatedData(wrap),
  });
}

export function createPossessionAcknowledgement(
  wrap: WrappedContentKeyV1,
  contentKey: Uint8Array,
): PossessionAcknowledgementV1 {
  if (contentKey.length !== 32) throw new Error("network content key must be 32 bytes");
  const proof = hmac(sha256, contentKey, possessionAcknowledgementContext(wrap));
  return {
    version: 1,
    network_id: wrap.network_id,
    enrollment_request_id: wrap.enrollment_request_id,
    recipient_device_id: wrap.recipient_device_id,
    recipient_key_fingerprint: wrap.recipient_key_fingerprint,
    epoch: wrap.epoch,
    proof: {
      algorithm: POSSESSION_PROOF_ALGORITHM,
      value: encodeBase64URL(proof),
    },
  };
}

export function wrapEnrollmentContentKey(options: {
  readonly networkID: string;
  readonly epoch: number;
  readonly enrollmentRequestID: string;
  readonly recipientDeviceID: string;
  readonly recipient: X25519RecipientV1;
  readonly contentKey: Uint8Array;
  readonly randomBytes: RandomBytes;
}): { readonly wrap: WrappedContentKeyV1; readonly possessionProof: string } {
  if (!Number.isSafeInteger(options.epoch) || options.epoch <= 0) {
    throw new Error("invalid network content-key epoch");
  }
  if (options.contentKey.length !== 32) throw new Error("network content key must be 32 bytes");
  if (options.recipient.algorithm !== X25519_ALGORITHM) {
    throw new Error("unsupported content-key recipient");
  }
  const context = {
    network_id: options.networkID,
    epoch: options.epoch,
    recipient_device_id: options.recipientDeviceID,
    recipient_key_fingerprint: options.recipient.key_fingerprint,
    enrollment_request_id: options.enrollmentRequestID,
  };
  const sealed = wrapContentKey({
    recipientPublicKey: decodeBase64URL(options.recipient.public_key, 32),
    contentKey: options.contentKey,
    info: contentKeyWrapInfo(),
    associatedData: contentKeyWrapAssociatedData(context),
    randomBytes: options.randomBytes,
  });
  const wrap: WrappedContentKeyV1 = {
    version: 1,
    suite: CONTENT_KEY_WRAP_SUITE,
    ...context,
    encapsulated_key: encodeBase64URL(sealed.encapsulatedKey),
    ciphertext: encodeBase64URL(sealed.ciphertext),
  };
  return {
    wrap,
    possessionProof: createPossessionAcknowledgement(wrap, options.contentKey).proof.value,
  };
}
