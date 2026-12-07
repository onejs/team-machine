export type DeviceKeyStoreAvailability =
  | {
      readonly available: true;
      readonly provider: "one-secure-store" | "webcrypto-indexeddb";
    }
  | {
      readonly available: false;
      readonly reason: string;
    };

export type DeviceKeyMaterialV1 = {
  readonly version: 1;
  readonly algorithm: "X25519";
  readonly deviceID: string;
  readonly keyFingerprint: string;
  readonly publicKey: Uint8Array;
  readonly privateKey: Uint8Array;
  readonly createdAtMs: number;
};

export type StoredContentKeyV1 = {
  readonly version: 1;
  readonly networkID: string;
  readonly epoch: number;
  readonly key: Uint8Array;
  readonly installedAtMs: number;
};

// device private keys and plaintext content keys cross one persistence contract.
// platform adapters may implement it only with a hardware-backed/keychain-backed
// secret store; ordinary app storage is never an implementation option.
export interface DeviceKeyStore {
  availability(): Promise<DeviceKeyStoreAvailability>;
  listDeviceKeys(deviceID: string): Promise<readonly DeviceKeyMaterialV1[]>;
  saveDeviceKey(key: DeviceKeyMaterialV1): Promise<void>;
  removeDeviceKey(deviceID: string, keyFingerprint: string): Promise<void>;
  /** Clear all browser-origin key material when its cookie session logs out. */
  clear?(): Promise<void>;
  listContentKeys(networkID: string): Promise<readonly StoredContentKeyV1[]>;
  saveContentKey(key: StoredContentKeyV1): Promise<void>;
  removeContentKey(networkID: string, epoch: number): Promise<void>;
}

export class EncryptionEnrollmentUnavailableError extends Error {
  constructor(reason: string) {
    super(`encryption enrollment unavailable: ${reason}`);
    this.name = "EncryptionEnrollmentUnavailableError";
  }
}

export function createUnavailableDeviceKeyStore(reason: string): DeviceKeyStore {
  const unavailable = () => Promise.reject(new EncryptionEnrollmentUnavailableError(reason));
  return Object.freeze({
    availability: async () => ({ available: false as const, reason }),
    listDeviceKeys: unavailable,
    saveDeviceKey: unavailable,
    removeDeviceKey: unavailable,
    clear: unavailable,
    listContentKeys: unavailable,
    saveContentKey: unavailable,
    removeContentKey: unavailable,
  });
}
