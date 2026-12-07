import assert from "node:assert/strict";
import { wrapContentKey, type RandomBytes } from "limesync/encryption";
import {
  createUnavailableDeviceKeyStore,
  EncryptionEnrollmentUnavailableError,
  type DeviceKeyMaterialV1,
  type DeviceKeyStore,
  type StoredContentKeyV1,
} from "./deviceKeyStoreContract";
import { deviceKeyStore as macosDeviceKeyStore } from "./deviceKeyStore.macos";
import { deviceKeyStore as browserDeviceKeyStore } from "./deviceKeyStore.web";
import { decodeBase64URL, encodeBase64URL } from "./encoding";
import { enrollmentStatusFromPairRecord } from "./enrollmentCrypto";
import {
  EncryptionEnrollmentController,
  type EncryptionEnrollmentEvent,
  type EncryptionEnrollmentTransport,
} from "./enrollment";
import { acknowledgeRotationEpoch, beginPredecessorRetirement } from "./keyLifecycle";
import {
  CONTENT_KEY_WRAP_SUITE,
  contentKeyWrapAssociatedData,
  contentKeyWrapInfo,
  type CreateEncryptionEnrollmentRequestV1,
  type EncryptionEnrollmentStatusV1,
  type FetchWrappedContentKeyRequestV1,
  type PossessionAcknowledgementV1,
  type WrappedContentKeyV1,
} from "./protocol";

const contentKey = Uint8Array.from({ length: 32 }, (_, index) => index + 41);
const deterministicWrapRandom: RandomBytes = (length) =>
  Uint8Array.from({ length }, (_, index) => (index * 17 + 9) & 0xff);

let failures = 0;

await run("fails closed before key generation when secure storage is missing", async () => {
  let randomCalled = false;
  let transportCalled = false;
  const controller = new EncryptionEnrollmentController({
    store: createUnavailableDeviceKeyStore("no platform keystore"),
    expectedNetworkID: "network-1",
    randomBytes: (length) => {
      randomCalled = true;
      return new Uint8Array(length);
    },
    transport: {
      async createEnrollment() {
        transportCalled = true;
        throw new Error("must not reach transport");
      },
      async fetchWrappedContentKey() {
        throw new Error("must not reach transport");
      },
      async acknowledgePossession() {
        throw new Error("must not reach transport");
      },
      async getEnrollment() {
        throw new Error("must not reach transport");
      },
      async cancelEnrollment() {
        throw new Error("must not reach transport");
      },
      async listPendingEnrollments() {
        throw new Error("must not reach transport");
      },
      async storeWrappedContentKey() {
        throw new Error("must not reach transport");
      },
    },
  });

  await assert.rejects(
    controller.preparePostQREnrollment("phone-1"),
    EncryptionEnrollmentUnavailableError,
  );
  assert.equal(randomCalled, false);
  assert.equal(transportCalled, false);
});

await run("browser and macOS adapters report enrollment unavailable", async () => {
  assert.deepEqual(await browserDeviceKeyStore.availability(), {
    available: false,
    reason: "this browser has no approved private-key storage capability",
  });
  assert.deepEqual(await macosDeviceKeyStore.availability(), {
    available: false,
    reason: "the macOS host has no approved private-key storage capability",
  });
  await assert.rejects(
    browserDeviceKeyStore.listDeviceKeys("phone-1"),
    EncryptionEnrollmentUnavailableError,
  );
  await assert.rejects(
    macosDeviceKeyStore.listContentKeys("network-1"),
    EncryptionEnrollmentUnavailableError,
  );
});

await run("consumes the Rust pairing record without inventing a content-key epoch", async () => {
  const flow = await createFlow();
  const pairPending = enrollmentStatusFromPairRecord({
    networkID: "network-1",
    deviceID: "phone-1",
    record: {
      version: 1,
      request_id: "enrollment-1",
      algorithm: "X25519",
      public_key: flow.prepared.request.recipient.public_key,
      current_epoch: null,
      state: "pending",
      pairing_challenge: "challenge",
      identity_signature: "signature",
    },
  });
  assert.equal(pairPending.current_epoch, null);
  await assert.rejects(
    flow.controller.activatePendingEnrollment(pairPending),
    /no wrapped content-key epoch yet/,
  );
  assert.equal(flow.transport.fetchedRequests.length, 0);
});

await run("refuses to submit a recipient without its secure private key", async () => {
  const flow = await createFlow();
  const forged = {
    ...flow.prepared,
    request: {
      ...flow.prepared.request,
      recipient: {
        ...flow.prepared.request.recipient,
        key_fingerprint: encodeBase64URL(new Uint8Array(32)),
      },
    },
  };
  await assert.rejects(
    flow.controller.submitPreparedEnrollment(forged),
    /prepared enrollment private key is unavailable/,
  );
  assert.equal(flow.transport.createdRequests.length, 0);
});

await run("snapshots a prepared recipient before crossing an async trust boundary", async () => {
  const flow = await createFlow();
  const substituted = {
    ...flow.prepared.request,
    recipient: {
      ...flow.prepared.request.recipient,
      public_key: encodeBase64URL(new Uint8Array(32).fill(9)),
    },
  };
  let requestReads = 0;
  const drifting = {
    version: 1 as const,
    network_id: "network-1",
    get request() {
      requestReads += 1;
      return requestReads === 1 ? flow.prepared.request : substituted;
    },
  };

  await flow.controller.submitPreparedEnrollment(drifting);
  assert.equal(requestReads, 1);
  assert.deepEqual(flow.transport.createdRequests, [flow.prepared.request]);
});

await run("persists the recipient first, then moves pending enrollment to active", async () => {
  const flow = await createFlow();
  assert.equal(flow.prepared.network_id, "network-1");
  assert.equal("bootstrapPendingEnrollment" in flow.controller, false);
  assert.equal(flow.store.savedDeviceKeys.length, 1);
  assert.equal(flow.transport.createdRequests.length, 0);

  const pending = await flow.controller.submitPreparedEnrollment(flow.prepared);
  assert.equal(pending.state, "pending");
  assert.deepEqual(flow.transport.createdRequests[0], flow.prepared.request);

  const active = await flow.controller.activatePendingEnrollment(pending);
  assert.equal(active.state, "active");
  assert.deepEqual(active.acknowledged_epochs, [7]);
  assert.equal(flow.store.savedContentKeys.length, 1);
  assert.deepEqual(flow.store.savedContentKeys[0].key, contentKey);
  assert.deepEqual(await flow.controller.keyring.current(), { epoch: 7, key: contentKey });
  assert.equal(flow.transport.acknowledgements.length, 1);
});

await run("reuses the stored device identity when physical pairing is retried", async () => {
  const flow = await createFlow();
  const retried = await flow.controller.preparePostQREnrollment("phone-1");

  assert.deepEqual(retried, flow.prepared);
  assert.equal(flow.store.savedDeviceKeys.length, 1);
});

await run("snapshots edge status before fetching or persisting a content key", async () => {
  const flow = await createFlow();
  const pending = await flow.controller.submitPreparedEnrollment(flow.prepared);
  let networkReads = 0;
  const drifting = Object.defineProperty({ ...pending }, "network_id", {
    enumerable: true,
    get() {
      networkReads += 1;
      return networkReads <= 2 ? "network-1" : "attacker-network";
    },
  }) as EncryptionEnrollmentStatusV1;

  await flow.controller.activatePendingEnrollment(drifting);
  assert.equal(networkReads, 1);
  assert.equal(flow.transport.fetchedRequests[0].network_id, "network-1");
  assert.equal(flow.store.savedContentKeys[0].networkID, "network-1");
});

await run("rejects a wrong-network status before key persistence", async () => {
  const flow = await createFlow();
  flow.transport.pending = { ...flow.transport.pending, network_id: "attacker-network" };
  await assert.rejects(
    flow.controller.submitPreparedEnrollment(flow.prepared),
    /network mismatch/,
  );
  assert.equal(flow.store.savedContentKeys.length, 0);
});

await run("first enrollment proves possession even when the edge claims it is active", async () => {
  const flow = await createFlow();
  const pending = await flow.controller.submitPreparedEnrollment(flow.prepared);
  flow.transport.pending = {
    ...pending,
    state: "active",
    current_epoch: 7,
    acknowledged_epochs: [7],
    activated_at_ms: 2100,
  };
  const active = await flow.controller.activatePendingEnrollment(flow.transport.pending);
  assert.equal(active.state, "active");
  assert.equal(flow.transport.acknowledgements.length, 1);
});

await run("resumes an idempotent active enrollment and restores its wrapped key", async () => {
  const flow = await createFlow();
  const pending = await flow.controller.submitPreparedEnrollment(flow.prepared);
  const active = await flow.controller.activatePendingEnrollment(pending);
  if (active.state !== "active") throw new Error("test enrollment did not activate");
  await flow.store.removeContentKey(active.network_id, active.current_epoch);

  const resumed = new EncryptionEnrollmentController({
    store: flow.store,
    transport: flow.transport,
    expectedNetworkID: "network-1",
    randomBytes: sequentialDeterministicRandom(),
    now: () => 3000,
  });
  const idempotent = await resumed.submitPreparedEnrollment(flow.prepared);
  assert.equal(idempotent.state, "active");
  const restored = await resumed.activatePendingEnrollment(idempotent);
  assert.equal(restored.state, "active");
  assert.deepEqual(await resumed.keyring.current(), { epoch: 7, key: contentKey });
  assert.equal(flow.transport.acknowledgements.length, 2);
});

await run("does not expose a current write key while acknowledgement stays pending", async () => {
  const flow = await createFlow();
  const pending = await flow.controller.submitPreparedEnrollment(flow.prepared);
  flow.transport.acknowledgePossession = async (acknowledgement) => {
    flow.transport.acknowledgements.push(acknowledgement);
    return pending;
  };
  await assert.rejects(
    flow.controller.activatePendingEnrollment(pending),
    /acknowledgement did not activate device/,
  );
  assert.equal(await flow.controller.keyring.current(), undefined);
  assert.deepEqual(await flow.controller.keyring.get(7), contentKey);
});

await run("rejects a wrapped key for the wrong recipient or hpke context", async () => {
  const wrongRecipient = await createFlow();
  const pending = await wrongRecipient.controller.submitPreparedEnrollment(wrongRecipient.prepared);
  wrongRecipient.transport.wrap = {
    ...wrongRecipient.transport.wrap,
    recipient_device_id: "phone-attacker",
  };
  await assert.rejects(
    wrongRecipient.controller.activatePendingEnrollment(pending),
    /wrapped content key context mismatch/,
  );
  assert.equal(wrongRecipient.store.savedContentKeys.length, 0);

  const wrongContext = await createFlow({ sealWithEnrollmentRequestID: "wrong-request" });
  const pendingWrongContext = await wrongContext.controller.submitPreparedEnrollment(
    wrongContext.prepared,
  );
  await assert.rejects(wrongContext.controller.activatePendingEnrollment(pendingWrongContext));
  assert.equal(wrongContext.store.savedContentKeys.length, 0);
  assert.equal(wrongContext.transport.acknowledgements.length, 0);
});

await run("rejects a tampered hpke wrap before persistence or acknowledgement", async () => {
  const flow = await createFlow();
  const pending = await flow.controller.submitPreparedEnrollment(flow.prepared);
  const ciphertext = decodeBase64URL(flow.transport.wrap.ciphertext);
  ciphertext[ciphertext.length - 1] ^= 1;
  flow.transport.wrap = {
    ...flow.transport.wrap,
    ciphertext: encodeBase64URL(ciphertext),
  };

  await assert.rejects(flow.controller.activatePendingEnrollment(pending));
  assert.equal(flow.store.savedContentKeys.length, 0);
  assert.equal(flow.transport.acknowledgements.length, 0);
});

await run("rotates add-before-remove across every retained epoch", async () => {
  const flow = await createFlow();
  const pending = await flow.controller.submitPreparedEnrollment(flow.prepared);
  const active = await flow.controller.activatePendingEnrollment(pending);
  const predecessor = active.recipient.key_fingerprint;

  const { rotation } = await flow.controller.prepareDeviceKeyRotation(active, [6, 7]);
  assert.equal(rotation.phase, "enrolling-successor");
  assert.equal(flow.store.savedDeviceKeys.length, 2);

  await assert.rejects(
    flow.controller.removeRotationPredecessor(rotation),
    /cannot remove predecessor before successor activation/,
  );
  assert.equal(flow.store.removedDeviceKeys.length, 0);

  const epochSix = acknowledgeRotationEpoch(rotation, 6);
  assert.throws(
    () => beginPredecessorRetirement(epochSix),
    /cannot retire predecessor before successor has every retained epoch/,
  );
  const successorActive = acknowledgeRotationEpoch(epochSix, 7);
  assert.equal(successorActive.phase, "successor-active");
  const retiring = beginPredecessorRetirement(successorActive);
  const complete = await flow.controller.removeRotationPredecessor(retiring);
  assert.equal(complete.phase, "complete");
  assert.deepEqual(flow.store.removedDeviceKeys, [
    { deviceID: "phone-1", keyFingerprint: predecessor },
  ]);
});

await run("keeps private and content keys out of transport messages and events", async () => {
  const events: EncryptionEnrollmentEvent[] = [];
  const flow = await createFlow({ events });
  const pending = await flow.controller.submitPreparedEnrollment(flow.prepared);
  await flow.controller.activatePendingEnrollment(pending);

  const privateKey = encodeBase64URL(flow.store.savedDeviceKeys[0].privateKey);
  const plaintextContentKey = encodeBase64URL(contentKey);
  const observable = JSON.stringify({
    createdRequests: flow.transport.createdRequests,
    fetchedRequests: flow.transport.fetchedRequests,
    acknowledgements: flow.transport.acknowledgements,
    events,
  });
  assert.equal(observable.includes(privateKey), false);
  assert.equal(observable.includes(plaintextContentKey), false);
  assert.equal(Object.hasOwn(flow.prepared.request, "private_key"), false);
  assert.notEqual(flow.transport.acknowledgements[0].proof.value, plaintextContentKey);
});

await run("revoked status preserves historical reads but has no current write key", async () => {
  const flow = await createFlow();
  const pending = await flow.controller.submitPreparedEnrollment(flow.prepared);
  const active = await flow.controller.activatePendingEnrollment(pending);
  const revoked: EncryptionEnrollmentStatusV1 = {
    ...active,
    state: "revoked",
    revoked_at_ms: 3000,
  };
  await flow.controller.hydrateKeyring(revoked);
  assert.equal(await flow.controller.keyring.current(), undefined);
  assert.deepEqual(await flow.controller.keyring.get(7), contentKey);
});

if (failures > 0) process.exit(1);
console.log("secure client encryption enrollment tests passed");

async function createFlow(options?: {
  sealWithEnrollmentRequestID?: string;
  events?: EncryptionEnrollmentEvent[];
}) {
  const store = new MemoryDeviceKeyStore();
  const transport = new MemoryEnrollmentTransport(options?.sealWithEnrollmentRequestID);
  const controller = new EncryptionEnrollmentController({
    store,
    transport,
    expectedNetworkID: "network-1",
    randomBytes: sequentialDeterministicRandom(),
    now: () => 2000,
    onEvent: (event) => options?.events?.push(event),
  });
  const prepared = await controller.preparePostQREnrollment("phone-1");
  transport.prepare(prepared.request);
  return { controller, prepared, store, transport };
}

class MemoryDeviceKeyStore implements DeviceKeyStore {
  savedDeviceKeys: DeviceKeyMaterialV1[] = [];
  savedContentKeys: StoredContentKeyV1[] = [];
  removedDeviceKeys: { deviceID: string; keyFingerprint: string }[] = [];

  async availability() {
    return { available: true as const, provider: "one-secure-store" as const };
  }

  async listDeviceKeys(deviceID: string) {
    return this.savedDeviceKeys.filter((key) => key.deviceID === deviceID);
  }

  async saveDeviceKey(key: DeviceKeyMaterialV1) {
    this.savedDeviceKeys.push(copyDeviceKey(key));
  }

  async removeDeviceKey(deviceID: string, keyFingerprint: string) {
    this.removedDeviceKeys.push({ deviceID, keyFingerprint });
    this.savedDeviceKeys = this.savedDeviceKeys.filter(
      (key) => key.deviceID !== deviceID || key.keyFingerprint !== keyFingerprint,
    );
  }

  async listContentKeys(networkID: string) {
    return this.savedContentKeys.filter((key) => key.networkID === networkID);
  }

  async saveContentKey(key: StoredContentKeyV1) {
    this.savedContentKeys = this.savedContentKeys.filter(
      (existing) => existing.networkID !== key.networkID || existing.epoch !== key.epoch,
    );
    this.savedContentKeys.push({ ...key, key: key.key.slice() });
  }

  async removeContentKey(networkID: string, epoch: number) {
    this.savedContentKeys = this.savedContentKeys.filter(
      (key) => key.networkID !== networkID || key.epoch !== epoch,
    );
  }
}

class MemoryEnrollmentTransport implements EncryptionEnrollmentTransport {
  createdRequests: CreateEncryptionEnrollmentRequestV1[] = [];
  fetchedRequests: FetchWrappedContentKeyRequestV1[] = [];
  acknowledgements: PossessionAcknowledgementV1[] = [];
  wrap!: WrappedContentKeyV1;
  pending!: EncryptionEnrollmentStatusV1;

  constructor(readonly sealWithEnrollmentRequestID?: string) {}

  prepare(request: CreateEncryptionEnrollmentRequestV1) {
    const wrapContext = {
      network_id: "network-1",
      epoch: 7,
      recipient_device_id: request.device_id,
      recipient_key_fingerprint: request.recipient.key_fingerprint,
      enrollment_request_id: this.sealWithEnrollmentRequestID ?? "enrollment-1",
    };
    const sealed = wrapContentKey({
      recipientPublicKey: decodeBase64URL(request.recipient.public_key, 32),
      contentKey,
      info: contentKeyWrapInfo(),
      associatedData: contentKeyWrapAssociatedData(wrapContext),
      randomBytes: deterministicWrapRandom,
    });
    this.wrap = {
      version: 1,
      suite: CONTENT_KEY_WRAP_SUITE,
      network_id: "network-1",
      epoch: 7,
      recipient_device_id: request.device_id,
      recipient_key_fingerprint: request.recipient.key_fingerprint,
      enrollment_request_id: "enrollment-1",
      encapsulated_key: encodeBase64URL(sealed.encapsulatedKey),
      ciphertext: encodeBase64URL(sealed.ciphertext),
    };
    this.pending = {
      version: 1,
      network_id: "network-1",
      enrollment_request_id: "enrollment-1",
      recipient_device_id: request.device_id,
      recipient: request.recipient,
      current_epoch: 7,
      wrapped_epochs: [7],
      acknowledged_epochs: [],
      state: "pending",
    };
  }

  async createEnrollment(
    request: CreateEncryptionEnrollmentRequestV1,
  ): Promise<EncryptionEnrollmentStatusV1> {
    this.createdRequests.push(request);
    return this.pending;
  }

  async fetchWrappedContentKey(request: FetchWrappedContentKeyRequestV1) {
    this.fetchedRequests.push(request);
    return this.wrap;
  }

  async getEnrollment() {
    return this.pending;
  }

  async cancelEnrollment() {}

  async listPendingEnrollments() {
    return { version: 1 as const, enrollments: [this.pending] };
  }

  async storeWrappedContentKey(request: {
    version: 1;
    wrap: WrappedContentKeyV1;
    possession_proof: string;
  }) {
    this.wrap = request.wrap;
    this.pending = {
      ...this.pending,
      current_epoch: request.wrap.epoch,
      wrapped_epochs: [request.wrap.epoch],
    };
    return this.pending;
  }

  async acknowledgePossession(
    acknowledgement: PossessionAcknowledgementV1,
  ): Promise<EncryptionEnrollmentStatusV1> {
    this.acknowledgements.push(acknowledgement);
    if (this.pending.current_epoch === null) throw new Error("test enrollment has no epoch");
    this.pending = {
      ...this.pending,
      state: "active" as const,
      current_epoch: this.pending.current_epoch,
      acknowledged_epochs: [7],
      activated_at_ms: 2500,
    };
    return this.pending;
  }
}

function copyDeviceKey(key: DeviceKeyMaterialV1): DeviceKeyMaterialV1 {
  return {
    ...key,
    publicKey: key.publicKey.slice(),
    privateKey: key.privateKey.slice(),
  };
}

function sequentialDeterministicRandom(): RandomBytes {
  let sample = 0;
  return (length) => {
    sample += 1;
    return Uint8Array.from({ length }, (_, index) => (index * 17 + sample * 29 + 9) & 0xff);
  };
}

async function run(name: string, test: () => Promise<void>) {
  try {
    await test();
    console.log(`ok   ${name}`);
  } catch (error) {
    failures += 1;
    console.error(`FAIL ${name}`);
    console.error(error);
  }
}
