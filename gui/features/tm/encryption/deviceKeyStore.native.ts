import { One } from "one";
import { createSecureDeviceKeyStore } from "./secureDeviceKeyStore";

const options = {
  keychainAccessible: "whenUnlockedThisDeviceOnly",
  keychainService: "dev.tamagui.agentbus.encryption.v1",
} as const;

export const deviceKeyStore = createSecureDeviceKeyStore({
  async availability() {
    return { available: true, provider: "one-secure-store" };
  },
  getItem(key) {
    return One.SecureStore.getItem(key, options);
  },
  setItem(key, value) {
    return One.SecureStore.setItem(key, value, options);
  },
  removeItem(key) {
    return One.SecureStore.deleteItem(key, options);
  },
});
