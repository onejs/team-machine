import { isFixtureLaunch } from '~/features/tm/env'
import type { LaunchDaemonPairing } from '../modules/tm-local-token/src/index'

export type { LaunchDaemonPairing }

// the linux host imports the app into its own bun process
declare const Bun: { file(path: string): { exists(): Promise<boolean>; text(): Promise<string> } }

let localToken: string | null = null
let pairing: LaunchDaemonPairing | null = null

async function readConnectionFile(path: string) {
  const file = Bun.file(path)
  return (await file.exists()) ? (await file.text()).trim() : ''
}

export async function hydrateLaunchConnection() {
  if (isFixtureLaunch()) return
  const { env } = globalThis.process
  const state = env.TM_HOME ?? `${env.HOME}/.team-machine`
  try {
    const [token, pairedUrl, pairedToken] = await Promise.all([
      readConnectionFile(`${state}/serve-token`),
      readConnectionFile(`${state}/app-pairing/url`),
      readConnectionFile(`${state}/app-pairing/token`),
    ])
    localToken = token || null
    if (pairedUrl && pairedToken) pairing = { url: pairedUrl, token: pairedToken }
  } catch {
    console.error('Could not read the Linux daemon connection files')
  }
}

export const getLocalDaemonTokenSync = () => localToken
export const getLaunchDaemonPairingSync = () => pairing
