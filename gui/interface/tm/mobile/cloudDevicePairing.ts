import { One } from 'one'
import { Alert } from '~/interface/platform/alert'
import {
  loadConnectionProfile,
  saveConnectionProfile,
  type ConnectionProfile,
  type ResolvedEndpoint,
} from '~/features/tm/connectionProfile'
import { normalizeEndpointUrl } from '~/features/tm/fleetEndpoints'
import { pairAndActivateCloudConnection } from '~/features/tm/cloud/cloudPairing'
import { runTrustedDevicePairing, type PairingResumeState } from '~/features/tm/cloud/pairingDriver'
import {
  clearPendingTrustedDevicePairing,
  setPendingTrustedDevicePairing,
} from '~/features/tm/cloud/pendingTrustedDevicePairing'
import {
  displayTrustedDeviceFingerprint,
  type TrustedDevicePending,
} from '~/features/tm/cloud/trustedDeviceClient'
import { deviceKeyStore } from '~/features/tm/encryption/deviceKeyStore'
import { encodeBase64URL } from '~/features/tm/encryption/encoding'
import { generateDeviceKeyMaterial, publicRecipient } from '~/features/tm/encryption/enrollmentCrypto'
import { encryptionRandomBytes } from '~/features/tm/encryption/random'

const DIRECT_NETWORK_ID = 'direct'

function waitForNativeForeground(isCancelled: () => boolean): Promise<void> {
  return new Promise<void>((resolve, reject) => {
    if (One.AppState.current() === 'active') {
      resolve()
      return
    }
    const unsubscribe = One.AppState.subscribe((state) => {
      if (isCancelled()) {
        unsubscribe()
        reject(new Error('pairing was cancelled'))
      } else if (state === 'active') {
        unsubscribe()
        resolve()
      }
    })
  })
}

function subscribeNativeBackground(listener: () => void): () => void {
  return One.AppState.subscribe((state) => {
    if (state !== 'active') listener()
  })
}

// asks once per request. the app coming back resumes the same one, and Settings keeps its details meanwhile.
function deviceApprovalPrompt(title: string, scopeHint: string) {
  let open = false
  let asked: string | undefined
  return (pending: TrustedDevicePending) => {
    if (open || asked === pending.request_id) return
    open = true
    asked = pending.request_id
    showTrustedDeviceApprovalAlert(pending, title, scopeHint, () => {
      open = false
    })
  }
}

function showTrustedDeviceApprovalAlert(
  pending: TrustedDevicePending,
  title: string,
  scopeHint: string,
  onDismiss: () => void,
) {
  const command = `tm app relay device approve ${pending.request_id}`
  Alert.alert(
    title,
    `On the computer you scanned, open Settings → Connection → Pair a phone. If the fingerprints match, choose Approve. ${scopeHint} This phone keeps these details in Settings → Connection → Cloud sync while pairing waits.\n\n${displayTrustedDeviceFingerprint(pending.key_fingerprint)}\n\nOr run this command on that computer:\n${command}`,
    [
      {
        text: 'Copy command',
        onPress: () => {
          onDismiss()
          void One.Clipboard.setString(command).catch((error) => {
            Alert.alert('Copy failed', error instanceof Error ? error.message : String(error))
          })
        },
      },
      {
        text: 'Close',
        style: 'cancel',
        onPress: onDismiss,
      },
    ],
  )
}

export async function completeDirectPairing({ baseUrl, token, pin }: Pick<ResolvedEndpoint, 'baseUrl' | 'token' | 'pin'>) {
  const profile = loadConnectionProfile()
  if (!profile?.machineEncryptionKey || profile.cloud || profile.deviceID) return false
  if (pin || !token || token !== profile.token) return false
  const active = normalizeEndpointUrl(baseUrl)
  if (!profile.urls.some(url => normalizeEndpointUrl(url) === active)) return false
  await pairNativeDirectDevice(profile, { baseUrl, token, transport: 'direct' }, () => false)
  return !!loadConnectionProfile()?.deviceID
}

export async function pairNativeDirectDevice(
  profile: ConnectionProfile,
  endpoint: ResolvedEndpoint,
  isCancelled: () => boolean,
  pairingNonce?: string,
): Promise<void> {
  const daemonBearer = profile.token
  if (endpoint.transport !== 'direct' || !daemonBearer || !profile.machineEncryptionKey) {
    return
  }
  const availability = await deviceKeyStore.availability().catch(() => ({ available: false }))
  if (!availability.available) return

  const deviceID = profile.deviceID ?? `direct-${encodeBase64URL(encryptionRandomBytes(12))}`
  const existingKeys = await deviceKeyStore.listDeviceKeys(deviceID)
  let key = existingKeys.at(-1)
  if (!key) {
    key = generateDeviceKeyMaterial({
      deviceID,
      randomBytes: encryptionRandomBytes,
      createdAtMs: Date.now(),
    })
    await deviceKeyStore.saveDeviceKey(key)
  }

  let pendingRequestID: string | undefined
  const askApproval = deviceApprovalPrompt(
    'Approve this device',
    'Approval lets you resume or hand off finished chats.',
  )
  const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms))
  try {
    let resume: PairingResumeState | undefined
    for (;;) {
      if (isCancelled()) throw new Error('direct device pairing was cancelled')
      if (One.AppState.current() !== 'active') await waitForNativeForeground(isCancelled)
      const outcome = await runTrustedDevicePairing({
        pairingUrl: endpoint.baseUrl,
        daemonBearer,
        networkID: DIRECT_NETWORK_ID,
        deviceID,
        recipient: publicRecipient(key),
        pairingNonce,
        now: Date.now,
        sleep,
        shouldContinue: () => !isCancelled() && One.AppState.current() === 'active',
        subscribeBackground: subscribeNativeBackground,
        onPending: (pending) => {
          pendingRequestID = pending.request_id
          setPendingTrustedDevicePairing(pending)
          askApproval(pending)
        },
        resume,
      })
      if (outcome.status === 'active') {
        const current = loadConnectionProfile()
        if (
          isCancelled() || !current || current.cloud || current.token !== daemonBearer ||
          current.deviceID !== profile.deviceID ||
          current.machineEncryptionKey?.key_fingerprint !== profile.machineEncryptionKey.key_fingerprint
        ) {
          throw new Error('The connection changed during pairing.')
        }
        saveConnectionProfile({ ...current, deviceID })
        return
      }
      if (outcome.status === 'paused' && outcome.reason === 'backgrounded') {
        resume = outcome.resume
        continue
      }
      if (outcome.status === 'not-started' && outcome.reason === 'backgrounded') continue
      if (outcome.status === 'failed') {
        throw new Error(`device key enrollment failed: ${outcome.message}`)
      }
      throw new Error('device key enrollment timed out')
    }
  } finally {
    if (pendingRequestID) clearPendingTrustedDevicePairing(pendingRequestID)
  }
}

export async function pairNativeCloudProfile(
  profile: ConnectionProfile,
  isCancelled: () => boolean,
): Promise<ConnectionProfile> {
  const cloud = profile.cloud
  const machineEncryptionKey = profile.machineEncryptionKey
  const daemonBearer = profile.token
  if (!cloud || !machineEncryptionKey || !daemonBearer) {
    throw new Error('cloud pairing requires the complete physical QR trust anchor')
  }
  let pendingRequestID: string | undefined
  const askApproval = deviceApprovalPrompt(
    'Approve cloud pairing',
    'This approves the phone for your whole Team Machine network.',
  )
  try {
    const activated = await pairAndActivateCloudConnection({
      cloud,
      machineEncryptionKey,
      daemonBearer,
      store: deviceKeyStore,
      randomBytes: encryptionRandomBytes,
      isForeground: () => One.AppState.current() === 'active',
      waitForForeground: () => waitForNativeForeground(isCancelled),
      subscribeBackground: subscribeNativeBackground,
      onTrustedDevicePending: (pending) => {
        pendingRequestID = pending.request_id
        setPendingTrustedDevicePairing(pending)
        askApproval(pending)
      },
      isCancelled,
    })
    return {
      ...profile,
      cloudEnrollment: activated.target.status,
    }
  } finally {
    if (pendingRequestID) clearPendingTrustedDevicePairing(pendingRequestID)
  }
}
