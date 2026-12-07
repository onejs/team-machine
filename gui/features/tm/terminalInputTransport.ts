import type { CloudConnectionMode } from './cloud/cloudConnectionRuntime'

export function terminalInputModeAvailable(mode: CloudConnectionMode): boolean {
  return mode === 'daemon' || mode === 'edge'
}

export async function routeTerminalInput(options: {
  readonly mode: CloudConnectionMode
  readonly sessionID: string
  readonly bytesB64: string
  // returns whatever the carrier returns; awaited so a rejecting daemon carrier
  // (the detached POST lane) surfaces instead of becoming an unhandled rejection.
  readonly sendDaemon: () => unknown
  readonly sendEdge: (input: {
    readonly sessionID: string
    readonly bytesB64: string
  }) => Promise<void>
}): Promise<void> {
  if (options.mode === 'daemon') {
    await options.sendDaemon()
    return
  }
  if (options.mode === 'edge') {
    await options.sendEdge({ sessionID: options.sessionID, bytesB64: options.bytesB64 })
    return
  }
  throw new Error('terminal input requires an active terminal connection')
}
