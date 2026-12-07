import { EncryptionEnrollmentController } from "./encryption/enrollment"
import { createEdgeEncryptionEnrollmentTransport } from "./encryption/edgeTransport"
import { deviceKeyStore } from "./encryption/deviceKeyStore"
import { encryptionRandomBytes } from "./encryption/random"
import { generateDeviceKeyMaterial, publicRecipient } from "./encryption/enrollmentCrypto"
import { registerAssembledCloudEdge } from "./cloud/registerCloudEdge"
import { type CloudAnchorSource } from "./cloud/cloudTargetAssembly"
import { verifySignedFleetMembership, type SignedFleetMembershipV1 } from "./cloud/fleetRegistry"
import { parsePinnedMachineEncryptionKey } from "./cloud/machineTrust"
import {
  decodeBrowserBootstrapMaterial,
  encodeBrowserBootstrapMaterial,
  parseBrowserBootstrapAnchor,
  type BrowserBootstrapMaterialV1,
} from "./cloud/browserBootstrapContract"
import { requireCloudConnection, setBrowserCloudEdgeActive } from "./cloud/cloudConnectionRuntime"
import { setCloudZeroRequired } from "./cloud/cloudZeroTarget"
import { browserCloudOrigin, setBrowserCloudSession, type BrowserCloudSession } from "./browserSession"
import { getBrowserLocation, getBrowserSessionStorage, replaceBrowserHistory } from "./browserLocation"

const BOOTSTRAP_PARAMETER = "tm_bootstrap"
const TRUSTED_BROWSER_ANCHOR_STORAGE = "tm_browser_trust_anchor_v1"
let unregisterResolver: (() => void) | undefined
let enrollmentStatus: Awaited<ReturnType<EncryptionEnrollmentController["submitPreparedEnrollment"]>> | undefined
let enrollmentController: EncryptionEnrollmentController | undefined
let trustedAnchor: CloudAnchorSource | undefined
let trustedApproval: SignedFleetMembershipV1 | undefined

export function browserFleetMembership() {
  return trustedApproval
}

export type { BrowserBootstrapMaterialV1 }

/**
 * The fragment contains one opaque, single-use bootstrap secret. The secret's
 * non-secret trust material is supplied by the connected device, not by the
 * Worker response; this lets the browser pin the QR anchor before contacting
 * the edge. The nonce is never reused for a second issued link.
 */
export function encodeBrowserBootstrapSecret(material: BrowserBootstrapMaterialV1): string {
  if (material.version !== 1 || !/^[A-Za-z0-9_-]{1,128}$/.test(material.network_id) || !/^[A-Za-z0-9_-]{32,}$/.test(material.nonce)) {
    throw new Error("invalid browser bootstrap material")
  }
  const cloud = material.anchor.cloud
  const machineEncryptionKey = material.anchor.machineEncryptionKey
  if (!cloud || !machineEncryptionKey) throw new Error("browser bootstrap material has no trust anchor")
  // Deliberately pick public trust fields instead of serializing the QR object:
  // QRCloudFieldsV2 also carries the daemon device bearer, which must never be
  // placed in a URL fragment even though the fragment is not sent in requests.
  const safeMaterial = {
    ...material,
    anchor: {
      cloud: {
        version: cloud.version,
        origin: cloud.origin,
        networkID: cloud.networkID,
        deviceID: cloud.deviceID,
        pairingUrl: cloud.pairingUrl,
        adminIdentityPublicKey: cloud.adminIdentityPublicKey,
      },
      machineEncryptionKey,
    },
  }
  return encodeBrowserBootstrapMaterial(safeMaterial)
}

export function decodeBrowserBootstrapSecret(value: string): BrowserBootstrapMaterialV1 {
  return decodeBrowserBootstrapMaterial(value)
}

const browserLocation = getBrowserLocation()

// The hosted shell is public, but its runtime is cloud-only. This synchronous
// gate runs during module evaluation, before React can mount a daemon-backed
// Zero client or read a legacy URL/localStorage credential.
export const hostedBrowser = !!browserLocation &&
  browserLocation.protocol === "https:" &&
  !["localhost", "127.0.0.1"].includes(browserLocation.hostname)
if (hostedBrowser) {
  setCloudZeroRequired(true)
  requireCloudConnection()
}

// Scrub synchronously during module evaluation. The secret is retained only in
// this module's closure until the one exchange attempt; it never enters React
// state, storage, or a request URL.
const initialBootstrapSecret = browserLocation ? scrubBrowserBootstrapFragment(browserLocation) : undefined

const browserLogoutChannel = typeof window !== "undefined" && typeof BroadcastChannel !== "undefined"
  ? new BroadcastChannel("tm-browser-auth-logout")
  : undefined

browserLogoutChannel?.addEventListener("message", (event) => {
  if (!isRecord(event.data) || event.data.type !== "logout") return
  void clearBrowserAuthState()
})

/** Build the only link format accepted by the hosted browser bootstrap route. */
export function createBrowserBootstrapLink(secret: string, origin = getBrowserLocation()?.origin): string {
  if (!/^[A-Za-z0-9_.-]{32,}$/.test(secret)) throw new Error("invalid browser bootstrap secret")
  if (!origin) throw new Error("browser bootstrap origin is missing")
  return `${origin.replace(/\/$/, "")}/#${BOOTSTRAP_PARAMETER}=${encodeURIComponent(secret)}`
}

/** Scrub the fragment synchronously, before render/paint or async work. */
export function scrubBrowserBootstrapFragment(
  current: Pick<URL, "href"> | undefined = getBrowserLocation(),
  replace: typeof replaceBrowserHistory = replaceBrowserHistory,
): string | undefined {
  if (!current) return undefined
  const url = new URL(current.href)
  const secret = new URLSearchParams(url.hash.startsWith("#") ? url.hash.slice(1) : url.hash).get(BOOTSTRAP_PARAMETER) ?? undefined
  if (url.hash) replace(null, "", `${url.pathname}${url.search}`)
  return secret
}

export { scrubBrowserBootstrapFragment as consumeBrowserBootstrapFragment }

export async function initializeBrowserAuth(request: typeof fetch = globalThis.fetch): Promise<BrowserCloudSession | undefined> {
  if (typeof window === "undefined" || !hostedBrowser) return undefined
  const availability = await deviceKeyStore.availability()
  if (!availability.available) return undefined

  if (!trustedAnchor) loadStoredBrowserTrustAnchor()

  let deviceID: string | undefined
  if (initialBootstrapSecret) {
    const material = decodeBrowserBootstrapSecret(initialBootstrapSecret)
    trustBrowserAnchor(material.anchor, material.signed_approval)
    deviceID = `browser-${crypto.randomUUID().replaceAll("-", "")}`
    const key = generateDeviceKeyMaterial({ deviceID, randomBytes: encryptionRandomBytes, createdAtMs: Date.now() })
    await deviceKeyStore.saveDeviceKey(key)
    const response = await request("/auth/browser/exchange", {
      method: "POST",
      credentials: "include",
      headers: { "content-type": "application/json", accept: "application/json" },
      body: JSON.stringify({ bootstrap_secret: initialBootstrapSecret, device_id: deviceID, key_fingerprint: key.keyFingerprint }),
    })
    if (!response.ok) throw new Error("browser bootstrap was rejected")
  }

  const response = await request("/auth/browser/session", { credentials: "include", headers: { accept: "application/json" } })
  if (!response.ok) return undefined
  const value = await response.json() as { authenticated?: boolean; session_authenticated?: boolean; network_id?: string; device_id?: string; enrollment_request_id?: string; enrollment_state?: string }
  if (!(value.authenticated || value.session_authenticated) || !value.network_id || !value.device_id) return undefined
  const next = { networkID: value.network_id, deviceID: value.device_id, enrollmentRequestID: value.enrollment_request_id, enrollmentState: value.enrollment_state }
  setBrowserCloudSession(next)
  await prepareBrowserEnrollment(next, request)
  return next
}

export async function logoutBrowser(request: typeof fetch = globalThis.fetch): Promise<void> {
  await clearBrowserAuthState()
  browserLogoutChannel?.postMessage({ type: "logout" })
  const origin = getBrowserLocation()?.origin
  if (!origin) return
  await request("/auth/browser/logout", { method: "POST", credentials: "include", headers: { origin } })
}

async function clearBrowserAuthState(): Promise<void> {
  unregisterResolver?.()
  unregisterResolver = undefined
  setBrowserCloudEdgeActive(false)
  enrollmentStatus = undefined
  enrollmentController = undefined
  trustedAnchor = undefined
  trustedApproval = undefined
  getBrowserSessionStorage()?.removeItem(TRUSTED_BROWSER_ANCHOR_STORAGE)
  setBrowserCloudSession(undefined)
  const { clearSessionCache } = await import("./sessionCache")
  await clearSessionCache()
  try {
    await deviceKeyStore.clear?.()
  } catch {
    // In-memory auth is cleared even if a browser storage provider is
    // unavailable; a failed private-key deletion must never retain a session.
  }
}

function trustBrowserAnchor(anchorValue: unknown, approvalValue: unknown): void {
  if (!isAnchor(anchorValue)) throw new Error("browser cloud trust anchor is unavailable")
  parsePinnedMachineEncryptionKey(anchorValue.machineEncryptionKey)
  const approval = verifySignedFleetMembership(approvalValue, anchorValue.cloud!.adminIdentityPublicKey)
  if (approval.snapshot.network_id !== anchorValue.cloud!.networkID) throw new Error("browser approval network mismatch")
  const admin = approval.snapshot.machines.find((entry) => entry.encryption_key.machine_id === anchorValue.machineEncryptionKey!.machine_id)
  if (!admin || admin.state !== "active" || admin.encryption_key.key_fingerprint !== anchorValue.machineEncryptionKey!.key_fingerprint) {
    throw new Error("browser approval does not name the QR-pinned active machine")
  }
  if (trustedAnchor && !sameBrowserAnchor(trustedAnchor, anchorValue)) throw new Error("browser trust anchor changed during session")
  trustedAnchor = anchorValue
  trustedApproval = approval
  getBrowserSessionStorage()?.setItem(TRUSTED_BROWSER_ANCHOR_STORAGE, JSON.stringify({ anchor: anchorValue, signed_approval: approval }))
}

function loadStoredBrowserTrustAnchor(): void {
  const storage = getBrowserSessionStorage()
  if (!storage) return
  const raw = storage.getItem(TRUSTED_BROWSER_ANCHOR_STORAGE)
  if (!raw) return
  try {
    const value = JSON.parse(raw) as { anchor?: unknown; signed_approval?: unknown }
    trustBrowserAnchor(value.anchor, value.signed_approval)
  } catch {
    storage.removeItem(TRUSTED_BROWSER_ANCHOR_STORAGE)
  }
}

function sameBrowserAnchor(left: CloudAnchorSource, right: CloudAnchorSource): boolean {
  return left.cloud?.origin === right.cloud?.origin &&
    left.cloud?.networkID === right.cloud?.networkID &&
    left.cloud?.adminIdentityPublicKey === right.cloud?.adminIdentityPublicKey &&
    left.machineEncryptionKey?.machine_id === right.machineEncryptionKey?.machine_id &&
    left.machineEncryptionKey?.key_fingerprint === right.machineEncryptionKey?.key_fingerprint &&
    left.machineEncryptionKey?.public_key === right.machineEncryptionKey?.public_key
}

async function prepareBrowserEnrollment(session: BrowserCloudSession, request: typeof fetch) {
  const networkOrigin = browserCloudOrigin()
  if (!networkOrigin || !trustedAnchor || !trustedApproval) return
  const transport = createEdgeEncryptionEnrollmentTransport({ networkOrigin, credentials: "include", fetch: request })
  enrollmentController = new EncryptionEnrollmentController({
    store: deviceKeyStore,
    transport,
    expectedNetworkID: session.networkID,
    randomBytes: encryptionRandomBytes,
  })
  const prepared = await enrollmentController.preparePostQREnrollment(session.deviceID)
  enrollmentStatus = session.enrollmentRequestID
    ? await transport.getEnrollment(session.enrollmentRequestID)
    : await enrollmentController.submitPreparedEnrollment(prepared)
  if (enrollmentStatus.state === "revoked" || isCancelledEnrollmentStatus(enrollmentStatus)) {
    setBrowserCloudEdgeActive(false)
    return
  }
  if (enrollmentStatus.state === "pending") {
    void waitForBrowserApproval(session.networkID, enrollmentStatus.enrollment_request_id, transport)
  } else {
    await activateBrowserEnrollment(enrollmentStatus)
    installBrowserResolver(session)
  }
}

async function waitForBrowserApproval(networkID: string, requestID: string, transport: ReturnType<typeof createEdgeEncryptionEnrollmentTransport>) {
  for (;;) {
    await new Promise((resolve) => setTimeout(resolve, 5_000))
    if (!enrollmentController || !enrollmentStatus || enrollmentStatus.enrollment_request_id !== requestID) return
    let next
    try {
      next = await transport.getEnrollment(requestID)
    } catch {
      // A transient edge failure must not turn a pending enrollment into an
      // unhandled rejection. The cookie remains bound and the next poll retries
      // the same narrowly-authorized lifecycle route.
      continue
    }
    enrollmentStatus = next
    if (next.state === "revoked" || isCancelledEnrollmentStatus(next)) {
      setBrowserCloudEdgeActive(false)
      return
    }
    if (next.current_epoch !== null && next.wrapped_epochs.includes(next.current_epoch)) {
      try {
        await activateBrowserEnrollment(next)
      } catch {
        // The wrap may be briefly unavailable at the edge despite the status
        // snapshot. Keep the same bound request and retry on the next poll.
        continue
      }
      installBrowserResolver({ networkID, deviceID: next.recipient_device_id })
      return
    }
  }
}

async function activateBrowserEnrollment(status: NonNullable<typeof enrollmentStatus>) {
  if (!enrollmentController || status.current_epoch === null) return
  enrollmentStatus = await enrollmentController.activatePendingEnrollment(status)
}

function installBrowserResolver(session: BrowserCloudSession) {
  unregisterResolver?.()
  setBrowserCloudEdgeActive(true)
  unregisterResolver = registerAssembledCloudEdge(async () => {
    const status = enrollmentStatus
    if (!trustedAnchor || !trustedApproval || !status || status.state !== "active" || status.current_epoch === null) return null
    const admin = trustedApproval.snapshot.machines.find((entry) => entry.encryption_key.machine_id === trustedAnchor!.machineEncryptionKey!.machine_id)
    if (!admin || admin.state !== "active" || admin.encryption_key.key_fingerprint !== trustedAnchor!.machineEncryptionKey!.key_fingerprint) return null
    return { anchor: trustedAnchor, status, store: deviceKeyStore, credentials: "include" }
  })
}

function isAnchor(value: unknown): value is CloudAnchorSource & { cloud: NonNullable<CloudAnchorSource["cloud"]> } {
  try {
    parseBrowserBootstrapAnchor(value)
    return true
  } catch {
    return false
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

// The current enrollment protocol names revoked as the terminal state. Keep a
// defensive runtime check for older/edge responses that used cancelled without
// widening the typed protocol union or pretending it is a current state.
function isCancelledEnrollmentStatus(value: unknown): boolean {
  return isRecord(value) && value.state === "cancelled"
}
