import { Alert } from '~/interface/platform/alert'
import {
  connectionFailureMessage,
  loadConnectionProfile,
  resolveConnectionEndpointDetailed,
  saveConnectionProfile,
} from '~/features/tm/connectionProfile'
import { resolveCloudConnectBootstrap } from '~/features/tm/cloud/connectBootstrap'
import { handleNativeConnectionUrl, type NativeConnectionLinkActions } from './nativeConnectionLink'
import { pairNativeCloudProfile, pairNativeDirectDevice } from './cloudDevicePairing'

// the one place a connect link (scanned, opened or pasted) pairs this device, on iPhone and Mac.
export async function openConnectionLink(
  url: string | null,
  host: Pick<NativeConnectionLinkActions, 'configureConnection' | 'closeConnect' | 'dismissKeyboard' | 'openManualConnect'> & {
    isCancelled: () => boolean
  },
) {
  const result = await handleNativeConnectionUrl(
    url,
    {
      ...host,
      saveProfile: saveConnectionProfile,
      startCloudPairing: async (profile) => {
        saveConnectionProfile(await pairNativeCloudProfile(profile, host.isCancelled))
      },
      startDirectDevicePairing: async (profile, endpoint, pairingNonce) => {
        const paired = await pairNativeDirectDevice(profile, endpoint, host.isCancelled, pairingNonce)
        if (paired.deviceID) {
          const current = loadConnectionProfile()
          saveConnectionProfile({ ...(current ?? paired), deviceID: paired.deviceID })
        }
      },
      resolveCloudBootstrap: (payload, _profile, endpoint) => resolveCloudConnectBootstrap(payload, endpoint),
      onCloudPairingError: (message) => Alert.alert('Cloud pairing failed', message),
      onDirectDevicePairingError: (message) => Alert.alert('Device key pairing failed', message),
    },
    resolveConnectionEndpointDetailed,
  )
  if (typeof result !== 'string' && result.kind === 'unreachable') {
    Alert.alert(
      'Mac unavailable',
      connectionFailureMessage(
        result.failure,
        'Could not reach this Mac for cloud pairing. Connect Tailscale on this phone and the Mac, then scan again. No PIN is needed.',
      ),
    )
  }
  return result
}
