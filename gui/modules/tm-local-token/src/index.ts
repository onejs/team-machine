// default entry: platforms without the native module (web, android, node)
// have no local daemon token file to read.
export function getLocalDaemonTokenSync(): string | null {
  return null
}

export type LaunchDaemonPairing = { url: string; token: string }

export function getLaunchDaemonPairingSync(): LaunchDaemonPairing | null {
  return null
}

export async function hydrateLaunchConnection(): Promise<void> {}
