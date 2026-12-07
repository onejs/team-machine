import { xchacha20poly1305 } from '@noble/ciphers/chacha.js'

export async function decryptCapabilityChunk(
  key: Uint8Array,
  nonce: Uint8Array,
  associatedData: Uint8Array,
  ciphertext: Uint8Array,
) {
  'use background'
  return xchacha20poly1305(key, nonce, associatedData).decrypt(ciphertext)
}
