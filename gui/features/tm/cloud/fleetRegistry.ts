import { ed25519 } from "@noble/curves/ed25519.js";

import { decodeBase64URL } from "../encryption/encoding";
import { fingerprintPublicKey } from "../encryption/enrollmentCrypto";
import {
  parsePinnedMachineEncryptionKey,
  type PinnedMachineEncryptionKeyV1,
} from "./machineTrust";

const MAX_FLEET_MEMBERS = 512;

export type FleetKeyRotationV1 = {
  readonly version: 1;
  readonly previous_key_fingerprint: string;
  readonly authorized_by_machine_id: string;
  readonly authorized_at_revision: number;
};

export type FleetMachineMembershipV1 = {
  readonly version: 1;
  readonly state: "active" | "revoked";
  readonly encryption_key: PinnedMachineEncryptionKeyV1;
  readonly rotation: FleetKeyRotationV1 | null;
};

export type FleetDevicePrincipalV1 = {
  readonly version: 1;
  readonly algorithm: "X25519";
  readonly device_id: string;
  readonly public_key: string;
  readonly key_fingerprint: string;
};

export type FleetDeviceMembershipV1 = {
  readonly version: 1;
  readonly state: "active" | "revoked";
  readonly principal: FleetDevicePrincipalV1;
  readonly rotation: FleetKeyRotationV1 | null;
};

export type FleetMembershipSnapshotV1 = {
  readonly version: 1;
  readonly network_id: string;
  readonly revision: number;
  readonly issued_at_ms: number;
  readonly admin_machine_id: string;
  readonly machines: readonly FleetMachineMembershipV1[];
  readonly devices: readonly FleetDeviceMembershipV1[];
};

export type SignedFleetMembershipV1 = {
  readonly version: 1;
  readonly admin_identity_public_key: string;
  readonly snapshot: FleetMembershipSnapshotV1;
  readonly signature: string;
};

// compareAndSet must atomically write next only when the persisted revision
// still equals expectedRevision. null means that no snapshot is persisted.
export interface FleetRegistryPersistence {
  load(): Promise<unknown | null>;
  compareAndSet(
    expectedRevision: number | null,
    next: FleetMembershipSnapshotV1,
  ): Promise<boolean>;
}

export type FleetRegistryStore = {
  readonly snapshot: () => FleetMembershipSnapshotV1 | null;
  readonly applyAuthenticatedSnapshot: (
    value: unknown,
    authenticatedAdminPin: unknown,
  ) => Promise<FleetMembershipSnapshotV1>;
  readonly requireMachinePin: (machineID: string) => PinnedMachineEncryptionKeyV1;
  readonly requireDevicePrincipal: (deviceID: string) => FleetDevicePrincipalV1;
};

export function parseFleetMembershipSnapshot(value: unknown): FleetMembershipSnapshotV1 {
  const body = exactRecord(
    value,
    [
      "version",
      "network_id",
      "revision",
      "issued_at_ms",
      "admin_machine_id",
      "machines",
      "devices",
    ],
    "fleet membership snapshot",
  );
  if (
    body.version !== 1 ||
    !identifier(body.network_id) ||
    !positiveInteger(body.revision) ||
    !timestamp(body.issued_at_ms) ||
    !identifier(body.admin_machine_id) ||
    !Array.isArray(body.machines) ||
    !Array.isArray(body.devices) ||
    body.machines.length + body.devices.length > MAX_FLEET_MEMBERS
  ) {
    throw new Error("invalid fleet membership snapshot");
  }

  const machines = body.machines.map(parseFleetMachineMembership);
  const devices = body.devices.map(parseFleetDeviceMembership);
  const machineIDs = new Set<string>();
  for (const machine of machines) {
    const machineID = machine.encryption_key.machine_id;
    if (machineIDs.has(machineID)) {
      throw new Error(`fleet membership snapshot repeats machine ${machineID}`);
    }
    machineIDs.add(machineID);
    assertRotationAuthorized(
      machine.state,
      machine.rotation,
      body.admin_machine_id,
      body.revision,
      "machine",
    );
  }

  const deviceIDs = new Set<string>();
  for (const device of devices) {
    const deviceID = device.principal.device_id;
    if (deviceIDs.has(deviceID)) {
      throw new Error(`fleet membership snapshot repeats device ${deviceID}`);
    }
    deviceIDs.add(deviceID);
    assertRotationAuthorized(
      device.state,
      device.rotation,
      body.admin_machine_id,
      body.revision,
      "device",
    );
  }

  const admin = machines.find(
    (machine) => machine.encryption_key.machine_id === body.admin_machine_id,
  );
  if (!admin || admin.state !== "active") {
    throw new Error("fleet membership snapshot must contain its active admin machine");
  }

  machines.sort((left, right) => {
    const leftID = left.encryption_key.machine_id;
    const rightID = right.encryption_key.machine_id;
    return leftID < rightID ? -1 : leftID > rightID ? 1 : 0;
  });
  devices.sort((left, right) => {
    const leftID = left.principal.device_id;
    const rightID = right.principal.device_id;
    return leftID < rightID ? -1 : leftID > rightID ? 1 : 0;
  });
  return {
    version: 1,
    network_id: body.network_id,
    revision: body.revision,
    issued_at_ms: body.issued_at_ms,
    admin_machine_id: body.admin_machine_id,
    machines,
    devices,
  };
}

export function parseSignedFleetMembership(value: unknown): SignedFleetMembershipV1 {
  const body = exactRecord(
    value,
    ["version", "admin_identity_public_key", "snapshot", "signature"],
    "signed fleet membership",
  );
  if (
    body.version !== 1 ||
    typeof body.admin_identity_public_key !== "string" ||
    !canonicalBase64(body.admin_identity_public_key, 32) ||
    typeof body.signature !== "string" ||
    !canonicalBase64(body.signature, 64)
  ) {
    throw new Error("invalid signed fleet membership");
  }
  return {
    version: 1,
    admin_identity_public_key: body.admin_identity_public_key,
    snapshot: parseFleetMembershipSnapshot(body.snapshot),
    signature: body.signature,
  };
}

export function verifySignedFleetMembership(
  value: unknown,
  expectedAdminIdentityPublicKey: string,
): SignedFleetMembershipV1 {
  if (!canonicalBase64(expectedAdminIdentityPublicKey, 32)) {
    throw new Error("invalid pinned fleet admin identity");
  }
  const signed = parseSignedFleetMembership(value);
  if (signed.admin_identity_public_key !== expectedAdminIdentityPublicKey) {
    throw new Error("fleet membership signer does not match the physical QR anchor");
  }
  const encodedSnapshot = new TextEncoder().encode(JSON.stringify(signed.snapshot));
  const domain = new TextEncoder().encode("agentbus-fleet-membership-v1");
  const payload = new Uint8Array(domain.byteLength + 4 + encodedSnapshot.byteLength);
  payload.set(domain, 0);
  const view = new DataView(payload.buffer);
  view.setUint32(domain.byteLength, encodedSnapshot.byteLength);
  payload.set(encodedSnapshot, domain.byteLength + 4);
  if (
    !ed25519.verify(
      decodeCanonicalBase64(signed.signature, 64),
      payload,
      decodeCanonicalBase64(signed.admin_identity_public_key, 32),
    )
  ) {
    throw new Error("fleet membership signature is invalid");
  }
  return signed;
}

export function parseFleetDevicePrincipal(value: unknown): FleetDevicePrincipalV1 {
  const body = exactRecord(
    value,
    ["version", "algorithm", "device_id", "public_key", "key_fingerprint"],
    "fleet device principal",
  );
  if (
    body.version !== 1 ||
    body.algorithm !== "X25519" ||
    !identifier(body.device_id) ||
    typeof body.public_key !== "string" ||
    typeof body.key_fingerprint !== "string"
  ) {
    throw new Error("invalid fleet device principal");
  }
  let publicKey: Uint8Array;
  try {
    publicKey = decodeBase64URL(body.public_key, 32);
  } catch {
    throw new Error("invalid fleet device principal");
  }
  if (fingerprintPublicKey(publicKey) !== body.key_fingerprint) {
    throw new Error("fleet device principal fingerprint mismatch");
  }
  return {
    version: 1,
    algorithm: "X25519",
    device_id: body.device_id,
    public_key: body.public_key,
    key_fingerprint: body.key_fingerprint,
  };
}

export async function createFleetRegistryStore(options: {
  readonly networkID: string;
  readonly bootstrapAdminPin: unknown;
  readonly persistence: FleetRegistryPersistence;
}): Promise<FleetRegistryStore> {
  if (!identifier(options.networkID)) throw new Error("invalid fleet registry network ID");
  const bootstrapAdminPin = parsePinnedMachineEncryptionKey(options.bootstrapAdminPin);
  let current = await loadPersistedSnapshot(options.persistence, {
    networkID: options.networkID,
    adminMachineID: bootstrapAdminPin.machine_id,
  });
  let operationChain = Promise.resolve();

  const serialized = <T>(operation: () => Promise<T>): Promise<T> => {
    const result = operationChain.then(operation, operation);
    operationChain = result.then(
      () => undefined,
      () => undefined,
    );
    return result;
  };

  const applyAuthenticatedSnapshot = (
    value: unknown,
    authenticatedAdminPinValue: unknown,
  ): Promise<FleetMembershipSnapshotV1> =>
    serialized(async () => {
      const candidate = parseFleetMembershipSnapshot(value);
      assertSnapshotScope(candidate, options.networkID, bootstrapAdminPin.machine_id);
      const authenticatedAdminPin = parsePinnedMachineEncryptionKey(
        authenticatedAdminPinValue,
      );

      for (;;) {
        const currentAdminPin =
          current === null
            ? bootstrapAdminPin
            : requireActiveMachinePin(current, current.admin_machine_id);
        if (!samePin(authenticatedAdminPin, currentAdminPin)) {
          throw new Error("fleet membership snapshot was not authenticated by the current admin");
        }

        if (current === null) {
          assertBootstrapAdminTransition(candidate, bootstrapAdminPin);
        }
        const disposition = validateSnapshotTransition(current, candidate);
        if (disposition === "idempotent") return current!;

        const expectedRevision = current?.revision ?? null;
        if (await options.persistence.compareAndSet(expectedRevision, candidate)) {
          current = candidate;
          return candidate;
        }

        const beforeReload = current;
        const reloaded = await loadPersistedSnapshot(options.persistence, {
          networkID: options.networkID,
          adminMachineID: bootstrapAdminPin.machine_id,
        });
        if (reloaded === null) {
          throw new Error("fleet registry persistence removed a snapshot during commit");
        }
        if (
          beforeReload !== null &&
          reloaded.revision === beforeReload.revision &&
          snapshotsEqual(reloaded, beforeReload)
        ) {
          throw new Error("fleet registry persistence rejected an unchanged revision");
        }
        current = reloaded;
      }
    });

  return Object.freeze({
    snapshot: () => current,
    applyAuthenticatedSnapshot,
    requireMachinePin: (machineID: string) => {
      if (!identifier(machineID)) throw new Error("invalid fleet machine ID");
      if (current === null) throw new Error("fleet membership snapshot is unavailable");
      const machine = current.machines.find(
        (entry) => entry.encryption_key.machine_id === machineID,
      );
      if (!machine) throw new Error(`machine ${machineID} is not a trusted fleet member`);
      if (machine.state === "revoked") throw new Error(`machine ${machineID} is revoked`);
      return machine.encryption_key;
    },
    requireDevicePrincipal: (deviceID: string) => {
      if (!identifier(deviceID)) throw new Error("invalid fleet device ID");
      if (current === null) throw new Error("fleet membership snapshot is unavailable");
      const device = current.devices.find(
        (entry) => entry.principal.device_id === deviceID,
      );
      if (!device) {
        throw new Error(`device ${deviceID} is not an approved fleet principal`);
      }
      if (device.state === "revoked") throw new Error(`device ${deviceID} is revoked`);
      return device.principal;
    },
  });
}

function parseFleetMachineMembership(value: unknown): FleetMachineMembershipV1 {
  const body = exactRecord(
    value,
    ["version", "state", "encryption_key", "rotation"],
    "fleet machine membership",
  );
  if (body.version !== 1 || (body.state !== "active" && body.state !== "revoked")) {
    throw new Error("invalid fleet machine membership");
  }
  const rotation = body.rotation === null ? null : parseFleetKeyRotation(body.rotation);
  return {
    version: 1,
    state: body.state,
    encryption_key: parsePinnedMachineEncryptionKey(body.encryption_key),
    rotation,
  };
}

function parseFleetDeviceMembership(value: unknown): FleetDeviceMembershipV1 {
  const body = exactRecord(
    value,
    ["version", "state", "principal", "rotation"],
    "fleet device membership",
  );
  if (body.version !== 1 || (body.state !== "active" && body.state !== "revoked")) {
    throw new Error("invalid fleet device membership");
  }
  const rotation = body.rotation === null ? null : parseFleetKeyRotation(body.rotation);
  return {
    version: 1,
    state: body.state,
    principal: parseFleetDevicePrincipal(body.principal),
    rotation,
  };
}

function parseFleetKeyRotation(value: unknown): FleetKeyRotationV1 {
  const body = exactRecord(
    value,
    [
      "version",
      "previous_key_fingerprint",
      "authorized_by_machine_id",
      "authorized_at_revision",
    ],
    "fleet key rotation",
  );
  if (
    body.version !== 1 ||
    typeof body.previous_key_fingerprint !== "string" ||
    !identifier(body.authorized_by_machine_id) ||
    !positiveInteger(body.authorized_at_revision)
  ) {
    throw new Error("invalid fleet key rotation");
  }
  try {
    decodeBase64URL(body.previous_key_fingerprint, 32);
  } catch {
    throw new Error("invalid fleet key rotation");
  }
  return {
    version: 1,
    previous_key_fingerprint: body.previous_key_fingerprint,
    authorized_by_machine_id: body.authorized_by_machine_id,
    authorized_at_revision: body.authorized_at_revision,
  };
}

function assertRotationAuthorized(
  state: "active" | "revoked",
  rotation: FleetKeyRotationV1 | null,
  adminMachineID: string,
  revision: number,
  kind: "machine" | "device",
): void {
  if (
    rotation !== null &&
    (state !== "active" ||
      rotation.authorized_by_machine_id !== adminMachineID ||
      rotation.authorized_at_revision !== revision)
  ) {
    throw new Error(`fleet ${kind} rotation is not authorized by this snapshot`);
  }
}

async function loadPersistedSnapshot(
  persistence: FleetRegistryPersistence,
  expected: { readonly networkID: string; readonly adminMachineID: string },
): Promise<FleetMembershipSnapshotV1 | null> {
  const value = await persistence.load();
  if (value === null) return null;
  const snapshot = parseFleetMembershipSnapshot(value);
  assertSnapshotScope(snapshot, expected.networkID, expected.adminMachineID);
  return snapshot;
}

function assertSnapshotScope(
  snapshot: FleetMembershipSnapshotV1,
  networkID: string,
  adminMachineID: string,
): void {
  if (snapshot.network_id !== networkID || snapshot.admin_machine_id !== adminMachineID) {
    throw new Error("fleet membership snapshot does not match the pinned network admin");
  }
}

function assertBootstrapAdminTransition(
  candidate: FleetMembershipSnapshotV1,
  bootstrapAdminPin: PinnedMachineEncryptionKeyV1,
): void {
  const candidateAdmin = candidate.machines.find(
    (machine) => machine.encryption_key.machine_id === bootstrapAdminPin.machine_id,
  )!;
  if (samePin(candidateAdmin.encryption_key, bootstrapAdminPin)) {
    if (candidateAdmin.rotation !== null) {
      throw new Error("fleet machine rotation does not replace its predecessor key");
    }
    return;
  }
  if (
    candidateAdmin.rotation === null ||
    candidateAdmin.rotation.previous_key_fingerprint !== bootstrapAdminPin.key_fingerprint
  ) {
    throw new Error("fleet admin key replacement is missing its authorized rotation");
  }
}

function validateSnapshotTransition(
  previous: FleetMembershipSnapshotV1 | null,
  next: FleetMembershipSnapshotV1,
): "write" | "idempotent" {
  if (previous === null) return "write";
  if (next.revision < previous.revision) {
    throw new Error("fleet membership snapshot revision rollback");
  }
  if (next.revision === previous.revision) {
    if (snapshotsEqual(previous, next)) return "idempotent";
    throw new Error("fleet membership snapshot revision fork");
  }

  validateMembershipTransitions(previous.machines, next.machines, {
    kind: "machine",
    identity: (machine) => machine.encryption_key.machine_id,
    fingerprint: (machine) => machine.encryption_key.key_fingerprint,
    sameKey: (left, right) => samePin(left.encryption_key, right.encryption_key),
  });
  validateMembershipTransitions(previous.devices, next.devices, {
    kind: "device",
    identity: (device) => device.principal.device_id,
    fingerprint: (device) => device.principal.key_fingerprint,
    sameKey: (left, right) =>
      left.principal.public_key === right.principal.public_key &&
      left.principal.key_fingerprint === right.principal.key_fingerprint,
  });
  return "write";
}

function validateMembershipTransitions<T extends {
  readonly state: "active" | "revoked";
  readonly rotation: FleetKeyRotationV1 | null;
}>(
  previous: readonly T[],
  next: readonly T[],
  options: {
    readonly kind: "machine" | "device";
    readonly identity: (membership: T) => string;
    readonly fingerprint: (membership: T) => string;
    readonly sameKey: (left: T, right: T) => boolean;
  },
): void {
  const nextByIdentity = new Map(
    next.map((membership) => [options.identity(membership), membership]),
  );
  for (const priorMembership of previous) {
    const identity = options.identity(priorMembership);
    const nextMembership = nextByIdentity.get(identity);
    if (!nextMembership) {
      // complete snapshots retain revoked tombstones, so omission cannot erase
      // a revocation or make a later same-key reactivation look newly approved.
      throw new Error(`fleet ${options.kind} ${identity} was removed without revocation`);
    }

    if (options.sameKey(priorMembership, nextMembership)) {
      if (nextMembership.rotation !== null) {
        throw new Error(
          `fleet ${options.kind} ${identity} rotation does not replace its key`,
        );
      }
      if (priorMembership.state === "revoked" && nextMembership.state === "active") {
        throw new Error(
          `fleet ${options.kind} ${identity} cannot reactivate its revoked key`,
        );
      }
      continue;
    }

    if (
      nextMembership.state !== "active" ||
      nextMembership.rotation === null ||
      nextMembership.rotation.previous_key_fingerprint !==
        options.fingerprint(priorMembership)
    ) {
      throw new Error(
        `fleet ${options.kind} ${identity} key replacement is not authorized`,
      );
    }
  }

  const previousIdentities = new Set(previous.map(options.identity));
  for (const membership of next) {
    const identity = options.identity(membership);
    if (!previousIdentities.has(identity) && membership.rotation !== null) {
      throw new Error(`new fleet ${options.kind} ${identity} cannot claim a rotation`);
    }
  }
}

function requireActiveMachinePin(
  snapshot: FleetMembershipSnapshotV1,
  machineID: string,
): PinnedMachineEncryptionKeyV1 {
  const machine = snapshot.machines.find(
    (entry) => entry.encryption_key.machine_id === machineID,
  );
  if (!machine || machine.state !== "active") {
    throw new Error(`fleet admin machine ${machineID} is not active`);
  }
  return machine.encryption_key;
}

function snapshotsEqual(
  left: FleetMembershipSnapshotV1,
  right: FleetMembershipSnapshotV1,
): boolean {
  return JSON.stringify(left) === JSON.stringify(right);
}

function samePin(
  left: PinnedMachineEncryptionKeyV1,
  right: PinnedMachineEncryptionKeyV1,
): boolean {
  return (
    left.version === right.version &&
    left.machine_id === right.machine_id &&
    left.public_key === right.public_key &&
    left.key_fingerprint === right.key_fingerprint
  );
}

function exactRecord(
  value: unknown,
  fields: readonly string[],
  label: string,
): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new Error(`${label} must be an object`);
  }
  const body = value as Record<string, unknown>;
  if (Object.keys(body).sort().join(",") !== [...fields].sort().join(",")) {
    throw new Error(`${label} contains unknown or missing fields`);
  }
  return body;
}

function identifier(value: unknown): value is string {
  return typeof value === "string" && /^[A-Za-z0-9._:-]{1,128}$/.test(value);
}

function positiveInteger(value: unknown): value is number {
  return Number.isSafeInteger(value) && Number(value) > 0;
}

function canonicalBase64(value: string, expectedBytes: number): boolean {
  if (!/^[A-Za-z0-9+/]+={0,2}$/.test(value) || value.length % 4 !== 0) return false;
  try {
    const decoded = Uint8Array.from(atob(value), (character) => character.charCodeAt(0));
    if (decoded.byteLength !== expectedBytes) return false;
    let binary = "";
    for (const byte of decoded) binary += String.fromCharCode(byte);
    return btoa(binary) === value;
  } catch {
    return false;
  }
}

function decodeCanonicalBase64(value: string, expectedBytes: number): Uint8Array {
  if (!canonicalBase64(value, expectedBytes)) throw new Error("invalid canonical base64");
  return Uint8Array.from(atob(value), (character) => character.charCodeAt(0));
}

function timestamp(value: unknown): value is number {
  return Number.isSafeInteger(value) && Number(value) >= 0;
}
