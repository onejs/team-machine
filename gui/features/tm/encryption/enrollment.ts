import type { RandomBytes } from "limesync/encryption";
import {
  EncryptionEnrollmentUnavailableError,
  type DeviceKeyMaterialV1,
  type DeviceKeyStore,
} from "./deviceKeyStoreContract";
import {
  createPossessionAcknowledgement,
  generateDeviceKeyMaterial,
  publicRecipient,
  unwrapEnrollmentContentKey,
  wrapEnrollmentContentKey,
} from "./enrollmentCrypto";
import { EnrollmentKeyring } from "./enrollmentKeyring";
import { completePredecessorRetirement, createDeviceKeyRotation } from "./keyLifecycle";
import { snapshotEncryptionEnrollmentStatus } from "./enrollmentSnapshot";
export { snapshotEncryptionEnrollmentStatus };
import type {
  CreateEncryptionEnrollmentRequestV1,
  DeviceKeyRotationStateV1,
  EncryptionEnrollmentStatusV1,
  FetchWrappedContentKeyRequestV1,
  PendingEncryptionEnrollmentsV1,
  PossessionAcknowledgementV1,
  StoreWrappedContentKeyRequestV1,
  WrappedContentKeyV1,
} from "./protocol";

export interface EncryptionEnrollmentTransport {
  createEnrollment(
    request: CreateEncryptionEnrollmentRequestV1,
  ): Promise<EncryptionEnrollmentStatusV1>;
  fetchWrappedContentKey(request: FetchWrappedContentKeyRequestV1): Promise<WrappedContentKeyV1>;
  acknowledgePossession(
    acknowledgement: PossessionAcknowledgementV1,
  ): Promise<EncryptionEnrollmentStatusV1>;
  getEnrollment(enrollmentRequestID: string): Promise<EncryptionEnrollmentStatusV1>;
  cancelEnrollment(enrollmentRequestID: string): Promise<void>;
  listPendingEnrollments(): Promise<PendingEncryptionEnrollmentsV1>;
  storeWrappedContentKey(
    request: StoreWrappedContentKeyRequestV1,
  ): Promise<EncryptionEnrollmentStatusV1>;
}

export type PreparedEncryptionEnrollmentV1 = {
  readonly version: 1;
  readonly network_id: string;
  readonly request: CreateEncryptionEnrollmentRequestV1;
};

export type EncryptionEnrollmentEvent =
  | {
      readonly type: "enrollment.prepared";
      readonly deviceID: string;
      readonly keyFingerprint: string;
    }
  | {
      readonly type: "enrollment.pending" | "enrollment.active";
      readonly networkID: string;
      readonly enrollmentRequestID: string;
      readonly epoch: number | null;
      readonly keyFingerprint: string;
    }
  | {
      readonly type: "rotation.prepared" | "rotation.predecessor-removed";
      readonly networkID: string;
      readonly deviceID: string;
      readonly predecessorKeyFingerprint: string;
      readonly successorKeyFingerprint: string;
    };

export class EncryptionEnrollmentController {
  readonly keyring = new EnrollmentKeyring();
  readonly #store: DeviceKeyStore;
  readonly #transport: EncryptionEnrollmentTransport;
  readonly #expectedNetworkID: string;
  readonly #randomBytes: RandomBytes;
  readonly #now: () => number;
  readonly #onEvent: (event: EncryptionEnrollmentEvent) => void;

  constructor(options: {
    readonly store: DeviceKeyStore;
    readonly transport: EncryptionEnrollmentTransport;
    readonly expectedNetworkID: string;
    readonly randomBytes: RandomBytes;
    readonly now?: () => number;
    readonly onEvent?: (event: EncryptionEnrollmentEvent) => void;
  }) {
    this.#store = options.store;
    this.#transport = options.transport;
    if (!/^[A-Za-z0-9_-]{1,128}$/.test(options.expectedNetworkID)) {
      throw new Error("invalid expected encryption enrollment network");
    }
    this.#expectedNetworkID = options.expectedNetworkID;
    this.#randomBytes = options.randomBytes;
    this.#now = options.now ?? Date.now;
    this.#onEvent = options.onEvent ?? (() => {});
  }

  async availability() {
    return this.#store.availability();
  }

  async preparePostQREnrollment(deviceID: string): Promise<PreparedEncryptionEnrollmentV1> {
    await this.#requireSecureStorage();
    const stored = await this.#store.listDeviceKeys(deviceID);
    const key = stored.at(-1) ?? (await this.#generateAndPersistDeviceKey(deviceID));
    return this.#preparedEnrollment(key);
  }

  async #generateAndPersistDeviceKey(deviceID: string) {
    const key = generateDeviceKeyMaterial({
      deviceID,
      randomBytes: this.#randomBytes,
      createdAtMs: this.#now(),
    });
    // persistence precedes the first network-visible public-key request. a lost
    // response can therefore be resumed with the same private recipient key.
    await this.#store.saveDeviceKey(key);
    return key;
  }

  #preparedEnrollment(key: DeviceKeyMaterialV1): PreparedEncryptionEnrollmentV1 {
    const request: CreateEncryptionEnrollmentRequestV1 = {
      version: 1,
      device_id: key.deviceID,
      recipient: publicRecipient(key),
    };
    this.#onEvent({
      type: "enrollment.prepared",
      deviceID: key.deviceID,
      keyFingerprint: key.keyFingerprint,
    });
    return { version: 1, network_id: this.#expectedNetworkID, request };
  }

  async submitPreparedEnrollment(
    prepared: PreparedEncryptionEnrollmentV1,
  ): Promise<EncryptionEnrollmentStatusV1> {
    prepared = snapshotPreparedEnrollment(prepared);
    if (prepared.network_id !== this.#expectedNetworkID) {
      throw new Error("prepared enrollment network mismatch");
    }
    await this.#assertPreparedRecipientIsStored(prepared.request);
    const status = await this.#transport.createEnrollment(prepared.request);
    const snapshot = snapshotEncryptionEnrollmentStatus(status);
    this.#assertExpectedNetwork(snapshot);
    assertStatusRecipient(snapshot, prepared.request);
    if (snapshot.state === "revoked") throw new Error("encryption enrollment is revoked");
    this.#onEvent({
      type: snapshot.state === "active" ? "enrollment.active" : "enrollment.pending",
      networkID: snapshot.network_id,
      enrollmentRequestID: snapshot.enrollment_request_id,
      epoch: snapshot.current_epoch,
      keyFingerprint: snapshot.recipient.key_fingerprint,
    });
    return snapshot;
  }

  async activatePendingEnrollment(
    status: EncryptionEnrollmentStatusV1,
  ): Promise<EncryptionEnrollmentStatusV1> {
    status = snapshotEncryptionEnrollmentStatus(status);
    this.#assertExpectedNetwork(status);
    if (status.state === "revoked") throw new Error("encryption enrollment is revoked");
    if (status.current_epoch === null) {
      throw new Error("encryption enrollment has no wrapped content-key epoch yet");
    }
    const key = await this.#findRecipientKey(status);
    const request: FetchWrappedContentKeyRequestV1 = {
      version: 1,
      network_id: status.network_id,
      enrollment_request_id: status.enrollment_request_id,
      epoch: status.current_epoch,
    };
    const wrap = await this.#transport.fetchWrappedContentKey(request);
    assertWrapMatchesStatus(wrap, status);
    const contentKey = unwrapEnrollmentContentKey({ key, wrap });

    await this.#store.saveContentKey({
      version: 1,
      networkID: status.network_id,
      epoch: status.current_epoch,
      key: contentKey,
      installedAtMs: this.#now(),
    });
    // possession is not active until the acknowledgement is accepted. retain
    // the key for retry, but do not expose it as the writable epoch yet.
    this.keyring.install(status.current_epoch, contentKey, false);

    const acknowledgement = createPossessionAcknowledgement(wrap, contentKey);
    const active = snapshotEncryptionEnrollmentStatus(
      await this.#transport.acknowledgePossession(acknowledgement),
    );
    this.#assertExpectedNetwork(active);
    assertSameEnrollment(status, active);
    if (active.state !== "active" || !active.acknowledged_epochs.includes(status.current_epoch)) {
      throw new Error("encryption enrollment acknowledgement did not activate device");
    }
    this.keyring.setCurrentEpoch(active.current_epoch);
    this.#emitActive(active);
    return active;
  }

  async approvePendingEnrollment(
    active: EncryptionEnrollmentStatusV1,
    pending: EncryptionEnrollmentStatusV1,
  ): Promise<EncryptionEnrollmentStatusV1> {
    active = snapshotEncryptionEnrollmentStatus(active);
    pending = snapshotEncryptionEnrollmentStatus(pending);
    this.#assertExpectedNetwork(active);
    this.#assertExpectedNetwork(pending);
    if (active.state !== "active" || pending.state !== "pending") {
      throw new Error("an active enrollment can approve only a pending enrollment");
    }
    if (
      active.network_id !== pending.network_id ||
      active.current_epoch !== pending.current_epoch ||
      pending.current_epoch === null
    ) {
      throw new Error("enrollment approval epoch mismatch");
    }
    const contentKey = await this.keyring.get(active.current_epoch);
    if (!contentKey) throw new Error(`content key epoch ${active.current_epoch} is unavailable`);
    const sealed = wrapEnrollmentContentKey({
      networkID: pending.network_id,
      epoch: pending.current_epoch,
      enrollmentRequestID: pending.enrollment_request_id,
      recipientDeviceID: pending.recipient_device_id,
      recipient: pending.recipient,
      contentKey,
      randomBytes: this.#randomBytes,
    });
    const stored = snapshotEncryptionEnrollmentStatus(
      await this.#transport.storeWrappedContentKey({
        version: 1,
        wrap: sealed.wrap,
        possession_proof: sealed.possessionProof,
      }),
    );
    this.#assertExpectedNetwork(stored);
    assertSameEnrollment(pending, stored);
    return stored;
  }

  async hydrateKeyring(status: EncryptionEnrollmentStatusV1) {
    status = snapshotEncryptionEnrollmentStatus(status);
    this.#assertExpectedNetwork(status);
    const currentEpoch = status.state === "active" ? status.current_epoch : undefined;
    await this.keyring.hydrate(this.#store, status.network_id, currentEpoch);
  }

  async prepareDeviceKeyRotation(
    active: EncryptionEnrollmentStatusV1,
    retainedEpochs: readonly number[],
  ): Promise<{
    readonly prepared: PreparedEncryptionEnrollmentV1;
    readonly rotation: DeviceKeyRotationStateV1;
  }> {
    active = snapshotEncryptionEnrollmentStatus(active);
    this.#assertExpectedNetwork(active);
    if (active.state !== "active") throw new Error("only an active enrollment can rotate");
    await this.#requireSecureStorage();
    const prepared = this.#preparedEnrollment(
      await this.#generateAndPersistDeviceKey(active.recipient_device_id),
    );
    const rotation = createDeviceKeyRotation({
      networkID: active.network_id,
      deviceID: active.recipient_device_id,
      predecessorKeyFingerprint: active.recipient.key_fingerprint,
      successor: prepared.request.recipient,
      retainedEpochs,
    });
    this.#onEvent({
      type: "rotation.prepared",
      networkID: rotation.network_id,
      deviceID: rotation.recipient_device_id,
      predecessorKeyFingerprint: rotation.predecessor_key_fingerprint,
      successorKeyFingerprint: rotation.successor.key_fingerprint,
    });
    return { prepared, rotation };
  }

  async removeRotationPredecessor(
    rotation: DeviceKeyRotationStateV1,
  ): Promise<DeviceKeyRotationStateV1> {
    if (rotation.phase !== "retiring-predecessor") {
      throw new Error("cannot remove predecessor before successor activation");
    }
    if (
      !rotation.retained_epochs.every((epoch) =>
        rotation.successor_acknowledged_epochs.includes(epoch),
      )
    ) {
      throw new Error("cannot remove predecessor before successor has every retained epoch");
    }
    const deviceKeys = await this.#store.listDeviceKeys(rotation.recipient_device_id);
    const successor = deviceKeys.find(
      (key) => key.keyFingerprint === rotation.successor.key_fingerprint,
    );
    if (!successor) throw new Error("rotation successor private key is unavailable");
    const successorRecipient = publicRecipient(successor);
    if (successorRecipient.public_key !== rotation.successor.public_key) {
      throw new Error("stored rotation successor does not match rotation state");
    }
    await this.#store.removeDeviceKey(
      rotation.recipient_device_id,
      rotation.predecessor_key_fingerprint,
    );
    const complete = completePredecessorRetirement(rotation);
    this.#onEvent({
      type: "rotation.predecessor-removed",
      networkID: complete.network_id,
      deviceID: complete.recipient_device_id,
      predecessorKeyFingerprint: complete.predecessor_key_fingerprint,
      successorKeyFingerprint: complete.successor.key_fingerprint,
    });
    return complete;
  }

  async #requireSecureStorage() {
    const availability = await this.#store.availability();
    if (!availability.available) {
      throw new EncryptionEnrollmentUnavailableError(availability.reason);
    }
  }

  #assertExpectedNetwork(status: EncryptionEnrollmentStatusV1) {
    if (status.network_id !== this.#expectedNetworkID) {
      throw new Error("encryption enrollment network mismatch");
    }
  }

  async #findRecipientKey(status: EncryptionEnrollmentStatusV1) {
    const keys = await this.#store.listDeviceKeys(status.recipient_device_id);
    const key = keys.find(
      (candidate) => candidate.keyFingerprint === status.recipient.key_fingerprint,
    );
    if (!key) throw new Error("enrollment recipient private key is unavailable");
    assertKeyMatchesStatus(key, status);
    return key;
  }

  async #assertPreparedRecipientIsStored(request: CreateEncryptionEnrollmentRequestV1) {
    if (
      request.version !== 1 ||
      request.recipient.version !== 1 ||
      request.recipient.algorithm !== "X25519"
    ) {
      throw new Error("unsupported prepared enrollment recipient");
    }
    const keys = await this.#store.listDeviceKeys(request.device_id);
    const key = keys.find(
      (candidate) => candidate.keyFingerprint === request.recipient.key_fingerprint,
    );
    if (!key) throw new Error("prepared enrollment private key is unavailable");
    const recipient = publicRecipient(key);
    if (recipient.public_key !== request.recipient.public_key) {
      throw new Error("prepared enrollment public key does not match secure storage");
    }
  }

  #emitActive(status: Extract<EncryptionEnrollmentStatusV1, { state: "active" }>) {
    this.#onEvent({
      type: "enrollment.active",
      networkID: status.network_id,
      enrollmentRequestID: status.enrollment_request_id,
      epoch: status.current_epoch,
      keyFingerprint: status.recipient.key_fingerprint,
    });
  }
}

function snapshotPreparedEnrollment(value: unknown): PreparedEncryptionEnrollmentV1 {
  if (!isRecord(value)) throw new Error("invalid prepared enrollment");
  const request = value.request;
  if (!isRecord(request)) {
    throw new Error("invalid prepared enrollment");
  }
  const recipient = request.recipient;
  if (!isRecord(recipient)) throw new Error("invalid prepared enrollment");
  const snapshot = {
    version: value.version,
    network_id: value.network_id,
    request: {
      version: request.version,
      device_id: request.device_id,
      recipient: {
        version: recipient.version,
        algorithm: recipient.algorithm,
        public_key: recipient.public_key,
        key_fingerprint: recipient.key_fingerprint,
      },
    },
  };
  if (
    snapshot.version !== 1 ||
    typeof snapshot.network_id !== "string" ||
    !snapshot.network_id ||
    snapshot.request.version !== 1 ||
    typeof snapshot.request.device_id !== "string" ||
    !snapshot.request.device_id ||
    snapshot.request.recipient.version !== 1 ||
    snapshot.request.recipient.algorithm !== "X25519" ||
    typeof snapshot.request.recipient.public_key !== "string" ||
    !snapshot.request.recipient.public_key ||
    typeof snapshot.request.recipient.key_fingerprint !== "string" ||
    !snapshot.request.recipient.key_fingerprint
  ) {
    throw new Error("invalid prepared enrollment");
  }
  return snapshot as PreparedEncryptionEnrollmentV1;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function assertStatusRecipient(
  status: EncryptionEnrollmentStatusV1,
  request: CreateEncryptionEnrollmentRequestV1,
) {
  if (
    status.recipient_device_id !== request.device_id ||
    status.recipient.public_key !== request.recipient.public_key ||
    status.recipient.key_fingerprint !== request.recipient.key_fingerprint
  ) {
    throw new Error("enrollment status recipient mismatch");
  }
}

function assertKeyMatchesStatus(key: DeviceKeyMaterialV1, status: EncryptionEnrollmentStatusV1) {
  const recipient = publicRecipient(key);
  if (
    recipient.public_key !== status.recipient.public_key ||
    recipient.key_fingerprint !== status.recipient.key_fingerprint
  ) {
    throw new Error("stored encryption recipient does not match enrollment");
  }
}

function assertWrapMatchesStatus(wrap: WrappedContentKeyV1, status: EncryptionEnrollmentStatusV1) {
  if (
    wrap.version !== 1 ||
    wrap.network_id !== status.network_id ||
    wrap.epoch !== status.current_epoch ||
    wrap.recipient_device_id !== status.recipient_device_id ||
    wrap.recipient_key_fingerprint !== status.recipient.key_fingerprint ||
    wrap.enrollment_request_id !== status.enrollment_request_id
  ) {
    throw new Error("wrapped content key context mismatch");
  }
}

function assertSameEnrollment(
  before: EncryptionEnrollmentStatusV1,
  after: EncryptionEnrollmentStatusV1,
) {
  if (
    before.network_id !== after.network_id ||
    before.enrollment_request_id !== after.enrollment_request_id ||
    before.recipient_device_id !== after.recipient_device_id ||
    before.recipient.key_fingerprint !== after.recipient.key_fingerprint ||
    before.recipient.public_key !== after.recipient.public_key ||
    before.current_epoch !== after.current_epoch
  ) {
    throw new Error("enrollment acknowledgement changed enrollment identity");
  }
}
