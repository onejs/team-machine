import { One } from "one";
import { sha256 } from "@noble/hashes/sha2.js";

import { encodeBase64URL } from "../encryption/encoding";
import { createFleetRegistryPersistence as createPersistence } from "./fleetRegistryPersistenceCore";

const options = {
  keychainAccessible: "whenUnlockedThisDeviceOnly",
  keychainService: "dev.tamagui.agentbus.fleet.v1",
} as const;

export function createFleetRegistryPersistence(networkID: string, adminMachineID: string) {
  const scope = new TextEncoder().encode(`${networkID}\0${adminMachineID}`);
  const key = `agentbus.fleet.v1.${encodeBase64URL(sha256(scope))}`;
  return createPersistence({
    key,
    host: {
      async getItem(storageKey) {
        return One.SecureStore.getItem(storageKey, options);
      },
      setItem(storageKey, value) {
        return One.SecureStore.setItem(storageKey, value, options);
      },
    },
  });
}
