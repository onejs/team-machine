import type { EncryptionKeyring } from "limesync/encryption";
import type { DeviceKeyStore } from "./deviceKeyStoreContract";

export class EnrollmentKeyring implements EncryptionKeyring {
  readonly #keys = new Map<number, Uint8Array>();
  #currentEpoch: number | undefined;

  async hydrate(store: DeviceKeyStore, networkID: string, currentEpoch?: number) {
    const stored = await store.listContentKeys(networkID);
    this.#keys.clear();
    for (const entry of stored) {
      // never accept a content key labeled for another network, even if the store
      // returned it for this query. the key encrypts and decrypts this
      // network's data, so a foreign-network key must not bind here.
      if (entry.networkID !== networkID) continue;
      this.#keys.set(entry.epoch, entry.key.slice());
    }
    this.setCurrentEpoch(currentEpoch);
  }

  install(epoch: number, key: Uint8Array, current: boolean) {
    if (!Number.isSafeInteger(epoch) || epoch <= 0 || key.length !== 32) {
      throw new Error("invalid content key");
    }
    this.#keys.set(epoch, key.slice());
    if (current) this.#currentEpoch = epoch;
  }

  remove(epoch: number) {
    this.#keys.delete(epoch);
    if (this.#currentEpoch === epoch) this.#currentEpoch = undefined;
  }

  setCurrentEpoch(epoch: number | undefined) {
    if (epoch !== undefined && !this.#keys.has(epoch)) {
      throw new Error(`content key epoch ${epoch} is unavailable`);
    }
    this.#currentEpoch = epoch;
  }

  async current() {
    if (this.#currentEpoch === undefined) return undefined;
    const key = this.#keys.get(this.#currentEpoch);
    return key ? { epoch: this.#currentEpoch, key: key.slice() } : undefined;
  }

  async get(epoch: number) {
    return this.#keys.get(epoch)?.slice();
  }
}
