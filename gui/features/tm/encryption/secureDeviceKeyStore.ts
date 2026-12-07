import {
  EncryptionEnrollmentUnavailableError,
  type DeviceKeyMaterialV1,
  type DeviceKeyStore,
  type DeviceKeyStoreAvailability,
  type StoredContentKeyV1,
} from "./deviceKeyStoreContract";
import { decodeBase64URL, encodeBase64URL } from "./encoding";

const VAULT_KEY = "agentbus.encryption.v1";

type SecureSecretStoreHost = {
  availability(): Promise<DeviceKeyStoreAvailability>;
  getItem(key: string): Promise<string | null>;
  setItem(key: string, value: string): Promise<void>;
  removeItem(key: string): Promise<void>;
};

type SerializedDeviceKey = {
  version: 1;
  algorithm: "X25519";
  device_id: string;
  key_fingerprint: string;
  public_key: string;
  private_key: string;
  created_at_ms: number;
};

type SerializedContentKey = {
  version: 1;
  network_id: string;
  epoch: number;
  key: string;
  installed_at_ms: number;
};

type SerializedVaultV1 = {
  version: 1;
  device_keys: SerializedDeviceKey[];
  content_keys: SerializedContentKey[];
};

export function createSecureDeviceKeyStore(host: SecureSecretStoreHost): DeviceKeyStore {
  let operationChain = Promise.resolve();
  const serialized = <T>(operation: () => Promise<T>): Promise<T> => {
    const result = operationChain.then(operation, operation);
    operationChain = result.then(
      () => undefined,
      () => undefined,
    );
    return result;
  };

  const requireAvailable = async () => {
    const availability = await host.availability();
    if (!availability.available) {
      throw new EncryptionEnrollmentUnavailableError(availability.reason);
    }
    return availability;
  };

  const readVault = async (): Promise<SerializedVaultV1> => {
    await requireAvailable();
    const stored = await host.getItem(VAULT_KEY);
    if (stored === null) return emptyVault();
    return parseVault(stored);
  };

  const writeVault = async (vault: SerializedVaultV1) => {
    if (vault.device_keys.length === 0 && vault.content_keys.length === 0) {
      await host.removeItem(VAULT_KEY);
      return;
    }
    await host.setItem(VAULT_KEY, JSON.stringify(vault));
  };

  const store: DeviceKeyStore = {
    availability: () => host.availability(),
    listDeviceKeys: (deviceID) =>
      serialized(async () => {
        const vault = await readVault();
        return vault.device_keys
          .filter((key) => key.device_id === deviceID)
          .map(deserializeDeviceKey);
      }),
    saveDeviceKey: (key) =>
      serialized(async () => {
        validateDeviceKeyMaterial(key);
        const vault = await readVault();
        const next = vault.device_keys.filter(
          (existing) =>
            existing.device_id !== key.deviceID || existing.key_fingerprint !== key.keyFingerprint,
        );
        next.push(serializeDeviceKey(key));
        await writeVault({ ...vault, device_keys: next });
      }),
    removeDeviceKey: (deviceID, keyFingerprint) =>
      serialized(async () => {
        const vault = await readVault();
        await writeVault({
          ...vault,
          device_keys: vault.device_keys.filter(
            (key) => key.device_id !== deviceID || key.key_fingerprint !== keyFingerprint,
          ),
        });
      }),
    listContentKeys: (networkID) =>
      serialized(async () => {
        const vault = await readVault();
        return vault.content_keys
          .filter((key) => key.network_id === networkID)
          .map(deserializeContentKey);
      }),
    saveContentKey: (key) =>
      serialized(async () => {
        validateContentKey(key);
        const vault = await readVault();
        const next = vault.content_keys.filter(
          (existing) => existing.network_id !== key.networkID || existing.epoch !== key.epoch,
        );
        next.push(serializeContentKey(key));
        await writeVault({ ...vault, content_keys: next });
      }),
    removeContentKey: (networkID, epoch) =>
      serialized(async () => {
        const vault = await readVault();
        await writeVault({
          ...vault,
          content_keys: vault.content_keys.filter(
            (key) => key.network_id !== networkID || key.epoch !== epoch,
          ),
        });
      }),
  };
  return Object.freeze(store);
}

function emptyVault(): SerializedVaultV1 {
  return { version: 1, device_keys: [], content_keys: [] };
}

function parseVault(value: string): SerializedVaultV1 {
  let parsed: unknown;
  try {
    parsed = JSON.parse(value);
  } catch {
    throw new Error("invalid encrypted device key vault");
  }
  if (!isRecord(parsed) || parsed.version !== 1) {
    throw new Error("unsupported encrypted device key vault");
  }
  if (!Array.isArray(parsed.device_keys) || !Array.isArray(parsed.content_keys)) {
    throw new Error("invalid encrypted device key vault");
  }
  const deviceKeys = parsed.device_keys.map(parseSerializedDeviceKey);
  const contentKeys = parsed.content_keys.map(parseSerializedContentKey);
  return { version: 1, device_keys: deviceKeys, content_keys: contentKeys };
}

function parseSerializedDeviceKey(value: unknown): SerializedDeviceKey {
  if (
    !isRecord(value) ||
    value.version !== 1 ||
    value.algorithm !== "X25519" ||
    typeof value.device_id !== "string" ||
    typeof value.key_fingerprint !== "string" ||
    typeof value.public_key !== "string" ||
    typeof value.private_key !== "string" ||
    !isTimestamp(value.created_at_ms)
  ) {
    throw new Error("invalid encrypted device key record");
  }
  decodeBase64URL(value.public_key, 32);
  decodeBase64URL(value.private_key, 32);
  return {
    version: 1,
    algorithm: "X25519",
    device_id: value.device_id,
    key_fingerprint: value.key_fingerprint,
    public_key: value.public_key,
    private_key: value.private_key,
    created_at_ms: value.created_at_ms,
  };
}

function parseSerializedContentKey(value: unknown): SerializedContentKey {
  if (
    !isRecord(value) ||
    value.version !== 1 ||
    typeof value.network_id !== "string" ||
    !isEpoch(value.epoch) ||
    typeof value.key !== "string" ||
    !isTimestamp(value.installed_at_ms)
  ) {
    throw new Error("invalid encrypted content key record");
  }
  decodeBase64URL(value.key, 32);
  return {
    version: 1,
    network_id: value.network_id,
    epoch: value.epoch,
    key: value.key,
    installed_at_ms: value.installed_at_ms,
  };
}

function serializeDeviceKey(key: DeviceKeyMaterialV1): SerializedDeviceKey {
  return {
    version: 1,
    algorithm: "X25519",
    device_id: key.deviceID,
    key_fingerprint: key.keyFingerprint,
    public_key: encodeBase64URL(key.publicKey),
    private_key: encodeBase64URL(key.privateKey),
    created_at_ms: key.createdAtMs,
  };
}

function deserializeDeviceKey(key: SerializedDeviceKey): DeviceKeyMaterialV1 {
  return {
    version: 1,
    algorithm: "X25519",
    deviceID: key.device_id,
    keyFingerprint: key.key_fingerprint,
    publicKey: decodeBase64URL(key.public_key, 32),
    privateKey: decodeBase64URL(key.private_key, 32),
    createdAtMs: key.created_at_ms,
  };
}

function serializeContentKey(key: StoredContentKeyV1): SerializedContentKey {
  return {
    version: 1,
    network_id: key.networkID,
    epoch: key.epoch,
    key: encodeBase64URL(key.key),
    installed_at_ms: key.installedAtMs,
  };
}

function deserializeContentKey(key: SerializedContentKey): StoredContentKeyV1 {
  return {
    version: 1,
    networkID: key.network_id,
    epoch: key.epoch,
    key: decodeBase64URL(key.key, 32),
    installedAtMs: key.installed_at_ms,
  };
}

function validateDeviceKeyMaterial(key: DeviceKeyMaterialV1) {
  if (
    key.version !== 1 ||
    key.algorithm !== "X25519" ||
    !key.deviceID ||
    !key.keyFingerprint ||
    key.publicKey.length !== 32 ||
    key.privateKey.length !== 32 ||
    !isTimestamp(key.createdAtMs)
  ) {
    throw new Error("invalid device key material");
  }
}

function validateContentKey(key: StoredContentKeyV1) {
  if (
    key.version !== 1 ||
    !key.networkID ||
    !isEpoch(key.epoch) ||
    key.key.length !== 32 ||
    !isTimestamp(key.installedAtMs)
  ) {
    throw new Error("invalid content key material");
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === "object" && !Array.isArray(value);
}

function isEpoch(value: unknown): value is number {
  return Number.isSafeInteger(value) && (value as number) > 0;
}

function isTimestamp(value: unknown): value is number {
  return Number.isSafeInteger(value) && (value as number) >= 0;
}
