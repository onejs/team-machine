import { getLaunchDaemonPairingSync, getLocalDaemonTokenSync } from 'tm-local-token'
import type { LaunchDaemonPairing } from 'tm-local-token'

// fallback bearer for an app bound to this machine's daemon. the packaged
// desktop/sim app runs as the same user as the daemon but holds no paired
// credential on a fresh install, so without this every request 401s once the
// daemon requires its bearer on loopback. the local token is attached only to
// loopback daemon urls: a remote pairing never receives this machine's bearer.
export function isLoopbackDaemonUrl(baseUrl: string | null | undefined): boolean {
  if (!baseUrl) return false
  let host: string
  try {
    host = new URL(baseUrl).hostname.toLowerCase()
  } catch {
    return false
  }
  // mirrors the daemon's is_loopback_host: trailing dots ignored, localhost or
  // a loopback IP. URL already canonicalizes IPv4/IPv6 spellings (2130706433
  // and 127.1 arrive as 127.0.0.1, v6 arrives bracketed), so anything outside
  // this set fails closed to no token.
  host = host.replace(/\.+$/, '')
  if (host === 'localhost' || host === '[::1]') return true
  const quad = host.split('.')
  return (
    quad.length === 4 &&
    quad[0] === '127' &&
    quad.slice(1).every((part) => /^\d{1,3}$/.test(part) && Number(part) <= 255)
  )
}

export function localLoopbackDaemonToken(
  baseUrl: string | null | undefined,
  readLocalToken: () => string | null = getLocalDaemonTokenSync,
): string | null {
  if (!isLoopbackDaemonUrl(baseUrl)) return null
  try {
    const token = readLocalToken()?.trim()
    return token ? token : null
  } catch {
    return null
  }
}

function origin(url: string): string | null {
  try {
    return new URL(url).origin
  } catch {
    return null
  }
}

// the daemon the host paired this launch with (the packaged desktop app reads
// it from user-only files on that machine). its bearer goes only to its own
// origin, so a stored or scanned pairing never receives it.
export function launchPairedDaemonUrl(
  readPairing: () => LaunchDaemonPairing | null = getLaunchDaemonPairingSync,
): string | null {
  return readPairing()?.url ?? null
}

export function launchPairedDaemonToken(
  baseUrl: string | null | undefined,
  readPairing: () => LaunchDaemonPairing | null = getLaunchDaemonPairingSync,
): string | null {
  const pairing = readPairing()
  if (!baseUrl || !pairing) return null
  const target = origin(baseUrl)
  return target !== null && target === origin(pairing.url) ? pairing.token : null
}
