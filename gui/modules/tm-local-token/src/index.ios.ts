import { LocalToken } from '../../../native/LocalTokenHost/LocalToken.swift'
import type { LaunchDaemonPairing } from './index'

export type { LaunchDaemonPairing } from './index'

let localToken: string | null = null
let pairing: LaunchDaemonPairing | null = null
let hydration: Promise<void> | undefined

export function hydrateLaunchConnection(): Promise<void> {
  return hydration ??= LocalToken.readLaunchCredentials().then(
    ({ localToken: token, pairedURL, pairedToken }) => {
      localToken = token || null
      if (pairedURL && pairedToken) pairing = { url: pairedURL, token: pairedToken }
    },
    () => {},
  )
}

export const getLocalDaemonTokenSync = () => localToken
export const getLaunchDaemonPairingSync = () => pairing
