import { createUnavailableDeviceKeyStore } from "./deviceKeyStoreContract";

// the macOS host has no Keychain bridge yet. a plaintext file or js storage path
// here would silently defeat enrollment.
export const deviceKeyStore = createUnavailableDeviceKeyStore(
  "the macOS host has no approved private-key storage capability",
);
