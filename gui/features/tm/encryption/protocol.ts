import { encodeProtocolContext } from "./encoding";

export const ENCRYPTION_ENROLLMENT_PROTOCOL_VERSION = 1 as const;
export const X25519_ALGORITHM = "X25519" as const;
export const CONTENT_KEY_WRAP_SUITE =
  "HPKE-v1-DHKEM-X25519-HKDF-SHA256-HKDF-SHA256-ChaCha20Poly1305" as const;
export const POSSESSION_PROOF_ALGORITHM = "HMAC-SHA256" as const;

export type X25519RecipientV1 = {
  readonly version: 1;
  readonly algorithm: typeof X25519_ALGORITHM;
  readonly public_key: string;
  readonly key_fingerprint: string;
};

// this is the only encryption payload a post-qr client sends before it has a
// wrapped content key. pairing credentials remain transport authentication.
export type CreateEncryptionEnrollmentRequestV1 = {
  readonly version: 1;
  readonly device_id: string;
  readonly recipient: X25519RecipientV1;
};

// exact client view of the Rust pairing lane's stable public record. network
// and device ids stay on the authenticated pair response/peer record instead
// of being duplicated inside this value.
export type PairEncryptionEnrollmentRecordV1 = {
  readonly version: 1;
  readonly request_id: string;
  readonly algorithm: typeof X25519_ALGORITHM;
  readonly public_key: string;
  readonly current_epoch: number | null;
  readonly state: "pending" | "active";
  readonly pairing_challenge: string;
  readonly identity_signature: string;
};

type EnrollmentStatusBaseV1 = {
  readonly version: 1;
  readonly network_id: string;
  readonly enrollment_request_id: string;
  readonly recipient_device_id: string;
  readonly recipient: X25519RecipientV1;
  readonly wrapped_epochs: readonly number[];
  readonly acknowledged_epochs: readonly number[];
};

export type EncryptionEnrollmentStatusV1 =
  | (EnrollmentStatusBaseV1 & {
      readonly state: "pending";
      readonly current_epoch: number | null;
    })
  | (EnrollmentStatusBaseV1 & {
      readonly state: "active";
      readonly current_epoch: number;
      readonly activated_at_ms?: number;
    })
  | (EnrollmentStatusBaseV1 & {
      readonly state: "revoked";
      readonly current_epoch: number | null;
      readonly revoked_at_ms: number;
      readonly successor_key_fingerprint?: string;
    });

export type FetchWrappedContentKeyRequestV1 = {
  readonly version: 1;
  readonly network_id: string;
  readonly enrollment_request_id: string;
  readonly epoch: number;
};

export type WrappedContentKeyV1 = {
  readonly version: 1;
  readonly suite: typeof CONTENT_KEY_WRAP_SUITE;
  readonly network_id: string;
  readonly epoch: number;
  readonly recipient_device_id: string;
  readonly recipient_key_fingerprint: string;
  readonly enrollment_request_id: string;
  readonly encapsulated_key: string;
  readonly ciphertext: string;
};

export type StoreWrappedContentKeyRequestV1 = {
  readonly version: 1;
  readonly wrap: WrappedContentKeyV1;
  /** Expected HMAC acknowledgement, computed by an enrolled key holder. */
  readonly possession_proof: string;
};

export type PendingEncryptionEnrollmentsV1 = {
  readonly version: 1;
  readonly enrollments: readonly EncryptionEnrollmentStatusV1[];
};

export type PossessionAcknowledgementV1 = {
  readonly version: 1;
  readonly network_id: string;
  readonly enrollment_request_id: string;
  readonly recipient_device_id: string;
  readonly recipient_key_fingerprint: string;
  readonly epoch: number;
  readonly proof: {
    readonly algorithm: typeof POSSESSION_PROOF_ALGORITHM;
    readonly value: string;
  };
};

export type DeviceKeyRotationStateV1 = {
  readonly version: 1;
  readonly network_id: string;
  readonly recipient_device_id: string;
  readonly predecessor_key_fingerprint: string;
  readonly successor: X25519RecipientV1;
  readonly retained_epochs: readonly number[];
  readonly successor_acknowledged_epochs: readonly number[];
  readonly phase: "enrolling-successor" | "successor-active" | "retiring-predecessor" | "complete";
};

export function contentKeyWrapInfo(): Uint8Array {
  return encodeProtocolContext("agentbus-content-key-wrap-info-v1", []);
}

export function contentKeyWrapAssociatedData(wrap: {
  readonly network_id: string;
  readonly epoch: number;
  readonly recipient_device_id: string;
  readonly recipient_key_fingerprint: string;
  readonly enrollment_request_id: string;
}): Uint8Array {
  return encodeProtocolContext("agentbus-content-key-wrap-aad-v1", [
    wrap.network_id,
    wrap.epoch,
    wrap.recipient_device_id,
    wrap.recipient_key_fingerprint,
    wrap.enrollment_request_id,
  ]);
}

export function possessionAcknowledgementContext(wrap: WrappedContentKeyV1): Uint8Array {
  return encodeProtocolContext("agentbus-content-key-possession-v1", [
    wrap.network_id,
    wrap.epoch,
    wrap.recipient_device_id,
    wrap.recipient_key_fingerprint,
    wrap.enrollment_request_id,
    wrap.encapsulated_key,
    wrap.ciphertext,
  ]);
}
