import {
  parsePinnedMachineEncryptionKey,
  type PinnedMachineEncryptionKeyV1,
} from '../../../features/tm/cloud/machineTrust'
import { decodeBase64URL } from '../../../features/tm/encryption/encoding'
import { fingerprintPublicKey } from '../../../features/tm/encryption/enrollmentCrypto'
import {
  parseQRCloudWireFields,
  type QRCloudFieldsV2,
} from '../../../features/tm/cloud/qrCloudFields'

const QR_CLOUD_WIRE_FIELDS = ['v', 'o', 'd', 'b', 'a'] as const
const LEGACY_QR_FIELDS = [
  'token',
  'name',
  'url',
  'urls',
  'tunnel',
  'pin',
  'machine_id',
  'machine_public_key',
  'machine_key_fingerprint',
  'cloud_version',
  'cloud_origin',
  'cloud_device_id',
  'cloud_device_token',
  'cloud_pairing_url',
  'cloud_admin_identity_public_key',
] as const

// what the phone decodes from a scanned QR (or a pasted string) to connect as a
// thin REST/WS client. the phone needs { daemon url(s), bearer token }. a payload
// can carry MULTIPLE candidate urls (tailnet + lan) — the caller happy-eyeballs
// whichever it can reach (see reachability.ts) — and, when a Cloudflare tunnel is
// up, an away-from-home { tunnelUrl, pin } so one scan configures home + away.
// accepted forms, most-specific first:
//   • team-machine://connect?t=<t>&u=<u1>&i=<id>&k=<key>
//       — canonical; machine key fields are the trusted physical-QR anchor
//   • {"us":["…","…"],"t":"…","x":"…","p":"…"} / {"u":"…",…}  — bare JSON
//   • http(s)://host:port/pair/<token>              — a federation invite QR; we take
//       the coordinator base as the daemon url (the pair token is NOT a client bearer,
//       so token is left empty and the caller falls back to manual entry for it)
//   • http(s)://host:port                           — a bare daemon url
//
// avoids `new URL` — Hermes' URL/searchParams support is partial; parse by hand.
// `baseUrl` is the first candidate (back-compat); `baseUrls` is the full list.
export type ConnectPayload = {
  baseUrl: string
  baseUrls: string[]
  token?: string
  // the Cloudflare-tunnel endpoint, when the daemon had one running at scan time.
  // authed by the PIN (not the bearer), so it carries its own credential.
  tunnelUrl?: string
  pin?: string
  machineEncryptionKey?: PinnedMachineEncryptionKeyV1
  // single-use proof carried only by a physical direct QR from `tm app connect`
  directPairingNonce?: string
  // v3 keeps the physical QR small. it carries the normal tunnel route so a
  // scan can always restore daemon access, while cloud bootstrap still requires
  // the direct bearer-authenticated route.
  cloudBootstrap?: true
  // the Cloudflare edge this phone was paired to, when the QR carried one. Absent
  // means no cloud pairing; a malformed value rejects the whole payload.
  cloud?: QRCloudFieldsV2
}

export type ConnectProbePlan = {
  baseUrls: string[]
  token?: string
  pin?: string
}

function queryParamAll(qs: string, key: string): string[] {
  const out: string[] = []
  for (const pair of qs.split('&')) {
    const eq = pair.indexOf('=')
    const k = eq < 0 ? pair : pair.slice(0, eq)
    if (decodeURIComponent(k) === key) {
      out.push(eq < 0 ? '' : decodeURIComponent(pair.slice(eq + 1)))
    }
  }
  return out
}

function queryParam(qs: string, key: string): string | undefined {
  return queryParamAll(qs, key)[0]
}

function clean(urls: string[]): string[] {
  const seen = new Set<string>()
  const out: string[] = []
  for (const u of urls) {
    const t = u.trim().replace(/\/+$/, '')
    if (t && !seen.has(t)) {
      seen.add(t)
      out.push(t)
    }
  }
  return out
}

function pack(
  urls: string[],
  token?: string,
  tunnelUrl?: string,
  pin?: string,
  machineEncryptionKey?: PinnedMachineEncryptionKeyV1,
  cloud?: QRCloudFieldsV2,
  cloudBootstrap?: true,
  directPairingNonce?: string,
): ConnectPayload | null {
  if (cloud && (!machineEncryptionKey || !token)) return null
  if (directPairingNonce && (cloud || cloudBootstrap || !machineEncryptionKey || !token)) return null
  const baseUrls = clean(urls)
  const tunnel = tunnelUrl?.trim().replace(/\/+$/, '') || undefined
  // a tunnel-only payload (no LAN candidates) is still valid — use the tunnel as
  // the base so a phone that only ever connects from away still works.
  const first = baseUrls[0] || tunnel
  if (!first) return null
  return {
    baseUrl: first,
    baseUrls,
    token: token || undefined,
    tunnelUrl: tunnel,
    pin: pin?.trim() || undefined,
    machineEncryptionKey,
    ...(directPairingNonce ? { directPairingNonce } : {}),
    ...(cloudBootstrap ? { cloudBootstrap } : {}),
    // only ADD the key when there is a value: a payload from a QR with no cloud
    // field must keep the exact shape it had before this field existed, so
    // anything comparing payloads structurally is unaffected.
    ...(cloud ? { cloud } : {}),
  }
}

export function parseConnectPayload(
  text: string,
  { allowBareUrl = true }: { allowBareUrl?: boolean } = {},
): ConnectPayload | null {
  const t = text.trim()
  if (!t) return null

  if (/^(?:team-machine|agentbus)(?:-dev)?:\/\//.test(t)) {
    const q = t.indexOf('?')
    if (q < 0) return null
    const qs = t.slice(q + 1)
    // decodeURIComponent THROWS on a malformed percent escape (`%ZZ`), so a
    // damaged scan would blow out of a parser whose contract is to return null.
    // Everything that decodes stays inside this guard.
    try {
      if (LEGACY_QR_FIELDS.some((name) => queryParamAll(qs, name).length > 0)) return null
      const urls = queryParamAll(qs, 'u')
      const machineEncryptionKey = parseMachineEncryptionKeyFields({
        machine_id: queryParam(qs, 'i'),
        public_key: queryParam(qs, 'k'),
      })
      if (machineEncryptionKey === null) return null
      const version = queryParam(qs, 'v')
      if (version === '3') {
        const tunnel = queryParam(qs, 'x')
        const pin = queryParam(qs, 'p')
        if (
          queryParamAll(qs, 'v').length !== 1 ||
          queryParamAll(qs, 't').length !== 1 ||
          urls.length > 3 ||
          queryParamAll(qs, 'i').length !== 1 ||
          queryParamAll(qs, 'k').length !== 1 ||
          ['o', 'd', 'b', 'a'].some((name) => queryParamAll(qs, name).length > 0) ||
          queryParamAll(qs, 'x').length > 1 ||
          queryParamAll(qs, 'p').length > 1 ||
          (!!tunnel !== !!pin) ||
          (urls.length === 0 && !tunnel) ||
          !queryParam(qs, 't') ||
          !machineEncryptionKey
        ) {
          return null
        }
        return pack(
          urls,
          queryParam(qs, 't'),
          tunnel,
          pin,
          machineEncryptionKey,
          undefined,
          true,
        )
      }
      const cloudValues = Object.fromEntries(
        QR_CLOUD_WIRE_FIELDS.map((name) => {
          const values = queryParamAll(qs, name)
          if (values.length > 1) throw new Error(`duplicate ${name}`)
          return [name, values[0]]
        }),
      ) as Record<(typeof QR_CLOUD_WIRE_FIELDS)[number], string | undefined>
      const cloud = parseQRCloudWireFields(
        cloudValues,
        queryParam(qs, 'i'),
        urls.length === 1 ? urls[0] : undefined,
      )
      if (cloud === null) return null
      const nonceValues = queryParamAll(qs, 'q')
      if (nonceValues.length > 1) return null
      const directPairingNonce = nonceValues[0]
      if (directPairingNonce !== undefined && !/^[A-Za-z0-9_-]{22}$/.test(directPairingNonce)) {
        return null
      }
      return pack(
        urls,
        queryParam(qs, 't'),
        queryParam(qs, 'x'),
        queryParam(qs, 'p'),
        machineEncryptionKey,
        cloud,
        undefined,
        directPairingNonce,
      )
    } catch {
      return null
    }
  }

  if (t.startsWith('{')) {
    try {
      const j = JSON.parse(t)
      if (LEGACY_QR_FIELDS.some((name) => Object.prototype.hasOwnProperty.call(j, name))) {
        return null
      }
      const token = typeof j.t === 'string' ? j.t : undefined
      const tunnel = typeof j.x === 'string' ? j.x : undefined
      const pin = typeof j.p === 'string' ? j.p : undefined
      const machineEncryptionKey = parseMachineEncryptionKeyFields({
        machine_id: j.i,
        public_key: j.k,
      })
      if (machineEncryptionKey === null) return null
      const urls = Array.isArray(j.us)
        ? j.us.filter((u: unknown): u is string => typeof u === 'string')
        : typeof j.u === 'string'
          ? [j.u]
          : []
      const cloud = parseQRCloudWireFields(
        { v: j.v, o: j.o, d: j.d, b: j.b, a: j.a },
        j.i,
        urls.length === 1 ? urls[0] : undefined,
      )
      if (cloud === null) return null
      if (urls.length > 0) return pack(urls, token, tunnel, pin, machineEncryptionKey, cloud)
      if (tunnel) return pack([], token, tunnel, pin, machineEncryptionKey, cloud)
    } catch {}
    return null
  }

  if (/^https?:\/\//.test(t)) {
    const pairIdx = t.indexOf('/pair/')
    if (pairIdx > 0) return pack([t.slice(0, pairIdx)])
    // a daemon url is an origin. every request appends its own /api path, so a
    // url carrying any other path is not a connect payload at all. the launch
    // url a simulator hands Linking.getInitialURL() is the app's own bundle
    // (http://host:port/bundle.js); accepting it made that bundle url the
    // prefilled daemon and opened the manual sheet on every cold start.
    return allowBareUrl && !hasPathBeyondRoot(t) ? pack([t]) : null
  }

  return null
}

// true when an http(s) url carries a path, query, or fragment beyond a bare `/`.
// avoids `new URL` for the same reason the rest of this module does: Hermes'
// URL support is partial.
function hasPathBeyondRoot(url: string): boolean {
  const rest = url.slice(url.indexOf('://') + 3)
  const separator = rest.search(/[/?#]/)
  return separator >= 0 && rest.slice(separator) !== '/'
}

function parseMachineEncryptionKeyFields(value: {
  machine_id: unknown
  public_key: unknown
}): PinnedMachineEncryptionKeyV1 | undefined | null {
  const present = Object.values(value).filter((entry) => entry !== undefined)
  if (present.length === 0) return undefined
  if (present.length !== 2) return null
  try {
    const publicKey = decodeBase64URL(value.public_key as string, 32)
    return parsePinnedMachineEncryptionKey({
      version: 1,
      ...value,
      key_fingerprint: fingerprintPublicKey(publicKey),
    })
  } catch {
    return null
  }
}

export function probePlansForConnectPayload(payload: ConnectPayload): ConnectProbePlan[] {
  const plans: ConnectProbePlan[] = []

  if (payload.token && payload.baseUrls.length > 0) {
    plans.push({ baseUrls: payload.baseUrls, token: payload.token })
  }

  if (payload.tunnelUrl && payload.pin) {
    plans.push({ baseUrls: [payload.tunnelUrl], pin: payload.pin })
  }

  return plans
}
