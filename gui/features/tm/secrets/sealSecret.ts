import { xchacha20poly1305 } from '@noble/ciphers/chacha.js'
import { x25519 } from '@noble/curves/ed25519.js'
import { hmac } from '@noble/hashes/hmac.js'
import { sha256 } from '@noble/hashes/sha2.js'
import { decodeBase64URL, encodeBase64URL } from '../encryption/encoding'

// the phone's half of `tm app secret` (src/commands/secret.rs): seal the password
// to the asking command's one-time key so the answer that syncs back through
// the inbox opens only in that process.
export const SEALED_SECRET_PREFIX = 'sealed:'
const KEY_CONTEXT = new TextEncoder().encode('tm-secret-v1')

export function sealSecret(
  requestPublicKey: string,
  itemId: string,
  secret: string,
  randomBytes: (length: number) => Uint8Array
): string {
  const cliPublic = decodeBase64URL(requestPublicKey, 32)
  const phonePrivate = randomBytes(32)
  const phonePublic = x25519.getPublicKey(phonePrivate)
  const shared = x25519.getSharedSecret(phonePrivate, cliPublic)
  const context = new Uint8Array(KEY_CONTEXT.length + 64)
  context.set(KEY_CONTEXT, 0)
  context.set(phonePublic, KEY_CONTEXT.length)
  context.set(cliPublic, KEY_CONTEXT.length + 32)
  const key = hmac(sha256, shared, context)
  const nonce = randomBytes(24)
  const ciphertext = xchacha20poly1305(key, nonce, new TextEncoder().encode(itemId)).encrypt(
    new TextEncoder().encode(secret)
  )
  phonePrivate.fill(0)
  shared.fill(0)
  key.fill(0)
  const out = new Uint8Array(32 + 24 + ciphertext.length)
  out.set(phonePublic, 0)
  out.set(nonce, 32)
  out.set(ciphertext, 56)
  return SEALED_SECRET_PREFIX + encodeBase64URL(out)
}

/// an answer as the owner reads it back: a sealed password is never shown.
export function answerDisplayText(answer: string) {
  return answer.startsWith(SEALED_SECRET_PREFIX) ? 'Shared the password' : answer
}
