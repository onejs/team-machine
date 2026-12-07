import { sha256 } from '@noble/hashes/sha2.js'

const encoder = new TextEncoder()

export function sha256Hex(input: string): string {
  const bytes = sha256(encoder.encode(input))
  let hex = ''
  for (let i = 0; i < bytes.length; i++) {
    hex += bytes[i]!.toString(16).padStart(2, '0')
  }
  return hex
}

export function shareContentDigest(source: string): string {
  return sha256Hex(source)
}
