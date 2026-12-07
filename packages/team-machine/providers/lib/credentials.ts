import { lstatSync, readFileSync, statSync } from 'node:fs'
import { join, relative, resolve } from 'node:path'
import type { HarnessCredentialBlob, HarnessCredentialsResult } from 'team-machine'

export const MAX_CREDENTIAL_BYTES = 1024 * 1024

export function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

export function normalizeHome(home?: string): string | null {
  const trimmed = home?.trim()
  return trimmed && trimmed.length > 0 ? trimmed : null
}

/**
 * Read a regular, non-symlink credential file confined within `home`.
 * Returns null when the file does not exist; throws on symlinks or oversize files.
 */
export function readRegularCredential(home: string, relPath: string): Buffer | null {
  const full = join(home, relPath)
  const rel = relative(resolve(home), resolve(full))
  if (rel.startsWith('..') || rel === '') {
    throw new Error(`credential path ${relPath} escapes account home`)
  }
  // Check every intermediate directory inside home for symlinks.
  const parts = relPath.split('/').filter(Boolean)
  let current = home
  for (let i = 0; i < parts.length - 1; i++) {
    current = join(current, parts[i]!)
    const meta = lstatSync(current, { throwIfNoEntry: false })
    if (!meta) return null
    if (meta.isSymbolicLink() || !meta.isDirectory()) {
      throw new Error(`${current} must be a real directory, not a symlink`)
    }
  }
  const meta = lstatSync(full, { throwIfNoEntry: false })
  if (!meta) return null
  if (meta.isSymbolicLink() || !meta.isFile()) {
    throw new Error(`${full} must be a regular file, not a symlink`)
  }
  if (meta.size === 0 || meta.size > MAX_CREDENTIAL_BYTES) {
    throw new Error(`${full} size must be between 1 byte and ${MAX_CREDENTIAL_BYTES} bytes`)
  }
  return readFileSync(full)
}

export function toBlob(path: string, bytes: Buffer): HarnessCredentialBlob {
  return { path, contentBase64: bytes.toString('base64') }
}

export function validateJsonObject(contentBase64?: string): HarnessCredentialsResult {
  const bytes = Buffer.from(contentBase64 ?? '', 'base64')
  if (bytes.length === 0 || bytes.length > MAX_CREDENTIAL_BYTES) {
    return { valid: false, error: `credential size must be between 1 and ${MAX_CREDENTIAL_BYTES} bytes` }
  }
  try {
    const parsed = JSON.parse(bytes.toString('utf8'))
    if (!isObject(parsed)) {
      return { valid: false, error: 'credential file must be a JSON object' }
    }
    return { valid: true }
  } catch {
    // never echo raw parser messages, which can quote secret bytes.
    return { valid: false, error: 'parse credential JSON: invalid JSON' }
  }
}

export function checkFileRestoreConflict(
  home: string | null,
  primaryFile: string,
  contentBase64?: string,
  force?: boolean,
): HarnessCredentialsResult {
  if (!home || force) return { hasKeychainItem: false }
  const target = join(home, primaryFile)
  const meta = lstatSync(target, { throwIfNoEntry: false })
  if (!meta) return { hasKeychainItem: false }
  if (!meta.isFile() || meta.isSymbolicLink()) {
    return {
      conflict: `${target} exists and is not a regular file; remove it or rerun with --force`,
      hasKeychainItem: false,
    }
  }
  const incoming = Buffer.from(contentBase64 ?? '', 'base64')
  const existing = statSync(target).size <= MAX_CREDENTIAL_BYTES ? readFileSync(target) : null
  if (!existing || !existing.equals(incoming)) {
    return {
      conflict: `${target} already contains a different credential; rerun with --force to replace it`,
      hasKeychainItem: false,
    }
  }
  return { hasKeychainItem: false }
}
