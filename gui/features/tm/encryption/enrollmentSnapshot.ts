import type { EncryptionEnrollmentStatusV1 } from "./protocol";

export function snapshotEncryptionEnrollmentStatus(value: unknown): EncryptionEnrollmentStatusV1 {
  if (!isRecord(value)) throw new Error("invalid encryption enrollment status");
  const recipient = value.recipient;
  if (!isRecord(recipient)) throw new Error("invalid encryption enrollment status");
  const state = value.state;
  const currentEpoch = value.current_epoch;
  const activatedAtMs = value.activated_at_ms;
  const revokedAtMs = value.revoked_at_ms;
  const successorKeyFingerprint = value.successor_key_fingerprint;
  const wrappedEpochs = snapshotEpochs(value.wrapped_epochs);
  const acknowledgedEpochs = snapshotEpochs(value.acknowledged_epochs);
  const base = {
    version: value.version,
    network_id: value.network_id,
    enrollment_request_id: value.enrollment_request_id,
    recipient_device_id: value.recipient_device_id,
    recipient: {
      version: recipient.version,
      algorithm: recipient.algorithm,
      public_key: recipient.public_key,
      key_fingerprint: recipient.key_fingerprint,
    },
    wrapped_epochs: wrappedEpochs,
    acknowledged_epochs: acknowledgedEpochs,
  };
  if (
    base.version !== 1 ||
    typeof base.network_id !== "string" ||
    !base.network_id ||
    typeof base.enrollment_request_id !== "string" ||
    !base.enrollment_request_id ||
    typeof base.recipient_device_id !== "string" ||
    !base.recipient_device_id ||
    base.recipient.version !== 1 ||
    base.recipient.algorithm !== "X25519" ||
    typeof base.recipient.public_key !== "string" ||
    !base.recipient.public_key ||
    typeof base.recipient.key_fingerprint !== "string" ||
    !base.recipient.key_fingerprint ||
    (currentEpoch !== null &&
      (!Number.isSafeInteger(currentEpoch) || Number(currentEpoch) <= 0))
  ) {
    throw new Error("invalid encryption enrollment status");
  }
  const snapshotBase = {
    version: 1 as const,
    network_id: base.network_id as string,
    enrollment_request_id: base.enrollment_request_id as string,
    recipient_device_id: base.recipient_device_id as string,
    recipient: {
      version: 1 as const,
      algorithm: "X25519" as const,
      public_key: base.recipient.public_key as string,
      key_fingerprint: base.recipient.key_fingerprint as string,
    },
    wrapped_epochs: wrappedEpochs,
    acknowledged_epochs: acknowledgedEpochs,
  };
  const epoch = currentEpoch === null ? null : Number(currentEpoch);
  if (state === "pending") {
    return { ...snapshotBase, state, current_epoch: epoch };
  }
  if (state === "active") {
    if (epoch === null) {
      throw new Error("active encryption enrollment has no current epoch");
    }
    if (
      activatedAtMs !== undefined &&
      (!Number.isSafeInteger(activatedAtMs) || Number(activatedAtMs) <= 0)
    ) {
      throw new Error("invalid encryption enrollment activation time");
    }
    return {
      ...snapshotBase,
      state,
      current_epoch: epoch,
      ...(activatedAtMs === undefined ? {} : { activated_at_ms: Number(activatedAtMs) }),
    };
  }
  if (state === "revoked") {
    if (!Number.isSafeInteger(revokedAtMs) || Number(revokedAtMs) <= 0) {
      throw new Error("invalid encryption enrollment revocation time");
    }
    if (successorKeyFingerprint !== undefined && typeof successorKeyFingerprint !== "string") {
      throw new Error("invalid encryption enrollment successor");
    }
    return {
      ...snapshotBase,
      state,
      current_epoch: epoch,
      revoked_at_ms: Number(revokedAtMs),
      ...(successorKeyFingerprint === undefined
        ? {}
        : { successor_key_fingerprint: successorKeyFingerprint }),
    };
  }
  throw new Error("invalid encryption enrollment state");
}

function snapshotEpochs(value: unknown) {
  const epochs = Array.isArray(value) ? [...value] : value;
  if (!Array.isArray(epochs)) throw new Error("invalid encryption enrollment epochs");
  for (const epoch of epochs) {
    if (!Number.isSafeInteger(epoch) || epoch <= 0) {
      throw new Error("invalid encryption enrollment epoch");
    }
  }
  return epochs as number[];
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}
