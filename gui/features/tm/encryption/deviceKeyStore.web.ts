import { createBrowserDeviceMasterKey } from "./browserDeviceMasterKey";
import {
  createUnavailableDeviceKeyStore,
  type DeviceKeyMaterialV1,
  type DeviceKeyStore,
  type DeviceKeyStoreAvailability,
  type StoredContentKeyV1,
} from "./deviceKeyStoreContract";

// WebCrypto cannot currently perform the X25519/noble operations used by the
// shared enrollment protocol on every supported browser. It can, however,
// hold an origin-bound non-extractable AES key in IndexedDB. We use that key
// only to wrap the protocol's raw recipient/content bytes; the wrapped values
// never enter localStorage, URL state, or the Zero database.
const DB_NAME = "team-machine-browser-keys";
const DB_VERSION = 1;
const RECORDS = "records";
const MASTER_KEY = "master";

export type { DeviceKeyStoreAvailability } from "./deviceKeyStoreContract";

class BrowserDeviceKeyStore implements DeviceKeyStore {
  async availability(): Promise<DeviceKeyStoreAvailability> {
    if (!globalThis.crypto?.subtle || ("isSecureContext" in globalThis && !globalThis.isSecureContext)) {
      return { available: false, reason: "WebCrypto non-extractable storage requires a secure context" };
    }
    try {
      const db = await openDatabase();
      await masterKey(db);
      db.close();
      return { available: true, provider: "webcrypto-indexeddb" };
    } catch {
      return { available: false, reason: "this browser cannot persist a non-extractable WebCrypto key" };
    }
  }

  async listDeviceKeys(deviceID: string) {
    return this.#list<DeviceKeyMaterialV1>(`device:${deviceID}:`).then((values) =>
      values.map(decodeDeviceKey).sort((a, b) => a.createdAtMs - b.createdAtMs));
  }

  async saveDeviceKey(key: DeviceKeyMaterialV1) {
    await this.#put(`device:${key.deviceID}:${key.keyFingerprint}`, key);
  }

  async removeDeviceKey(deviceID: string, keyFingerprint: string) {
    await this.#delete(`device:${deviceID}:${keyFingerprint}`);
  }

  async clear() {
    const db = await openDatabase();
    await request(db.transaction(RECORDS, "readwrite").objectStore(RECORDS).clear());
    db.close();
  }

  async listContentKeys(networkID: string) {
    return this.#list<StoredContentKeyV1>(`content:${networkID}:`).then((values) =>
      values.map(decodeContentKey).sort((a, b) => a.epoch - b.epoch));
  }

  async saveContentKey(key: StoredContentKeyV1) {
    await this.#put(`content:${key.networkID}:${key.epoch}`, key);
  }

  async removeContentKey(networkID: string, epoch: number) {
    await this.#delete(`content:${networkID}:${epoch}`);
  }

  async #put(id: string, value: DeviceKeyMaterialV1 | StoredContentKeyV1) {
    const db = await openDatabase();
    const key = await masterKey(db);
    const iv = crypto.getRandomValues(new Uint8Array(12));
    const plaintext = new TextEncoder().encode(JSON.stringify(encodeValue(value)));
    const ciphertext = new Uint8Array(await crypto.subtle.encrypt({ name: "AES-GCM", iv }, key, plaintext));
    await request(db.transaction(RECORDS, "readwrite").objectStore(RECORDS).put({ id, iv: [...iv], ciphertext: [...ciphertext] }));
    db.close();
  }

  async #list<T>(prefix: string): Promise<T[]> {
    const db = await openDatabase();
    const key = await masterKey(db);
    const records = await request<any[]>(db.transaction(RECORDS, "readonly").objectStore(RECORDS).getAll());
    db.close();
    const values: T[] = [];
    for (const record of records.filter((item) => typeof item.id === "string" && item.id.startsWith(prefix))) {
      try {
        const plaintext = await crypto.subtle.decrypt({ name: "AES-GCM", iv: new Uint8Array(record.iv) }, key, new Uint8Array(record.ciphertext));
        values.push(JSON.parse(new TextDecoder().decode(plaintext)) as T);
      } catch {
        // A tampered or unreadable record is ignored; callers fail closed if
        // the required key is absent or its enrollment context does not match.
      }
    }
    return values;
  }

  async #delete(id: string) {
    const db = await openDatabase();
    await request(db.transaction(RECORDS, "readwrite").objectStore(RECORDS).delete(id));
    db.close();
  }
}

async function openDatabase(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const open = indexedDB.open(DB_NAME, DB_VERSION);
    open.onerror = () => reject(open.error ?? new Error("browser key database failed to open"));
    open.onupgradeneeded = () => open.result.createObjectStore(RECORDS, { keyPath: "id" });
    open.onsuccess = () => resolve(open.result);
  });
}

async function masterKey(db: IDBDatabase): Promise<CryptoKey> {
  const existing = await request<any>(db.transaction(RECORDS, "readonly").objectStore(RECORDS).get(MASTER_KEY));
  if (existing?.key) return existing.key as CryptoKey;
  const key = await createBrowserDeviceMasterKey();
  await request(db.transaction(RECORDS, "readwrite").objectStore(RECORDS).put({ id: MASTER_KEY, key }));
  return key;
}

// Keep construction below the class declaration. Besides avoiding a temporal
// dead-zone during module evaluation, this makes the fail-closed provider choice
// observable before any enrollment request is sent.
export const deviceKeyStore: DeviceKeyStore = typeof indexedDB === "undefined"
  ? createUnavailableDeviceKeyStore("this browser has no approved private-key storage capability")
  : new BrowserDeviceKeyStore();

function request<T = unknown>(operation: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    operation.onerror = () => reject(operation.error ?? new Error("browser key database operation failed"));
    operation.onsuccess = () => resolve(operation.result);
  });
}

function encodeValue(value: DeviceKeyMaterialV1 | StoredContentKeyV1) {
  return "privateKey" in value
    ? { ...value, publicKey: [...value.publicKey], privateKey: [...value.privateKey] }
    : { ...value, key: [...value.key] };
}

function decodeDeviceKey(value: any): DeviceKeyMaterialV1 {
  return { ...value, publicKey: Uint8Array.from(value.publicKey), privateKey: Uint8Array.from(value.privateKey) };
}

function decodeContentKey(value: any): StoredContentKeyV1 {
  return { ...value, key: Uint8Array.from(value.key) };
}
