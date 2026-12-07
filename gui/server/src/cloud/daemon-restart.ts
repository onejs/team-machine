import { readFile } from 'node:fs/promises'
import { createConnection } from 'node:net'
import { join } from 'node:path'

import { teamMachineStateDir } from './state-paths'

export class DaemonRestarting extends Error {}

export async function daemonRestartOwner(): Promise<{ token: string } | undefined> {
  const dir = teamMachineStateDir()
  const bytes = await readFile(join(dir, 'daemon-restart.json'), 'utf8').catch((error) => {
    if (error instanceof Error && 'code' in error && error.code === 'ENOENT') return undefined
    throw error
  })
  if (bytes === undefined) return undefined
  const owner: unknown = JSON.parse(bytes)
  if (
    !owner || typeof owner !== 'object' ||
    !('token' in owner) || typeof owner.token !== 'string' || !/^[0-9a-f]{32}$/.test(owner.token) ||
    !('restarting' in owner) || typeof owner.restarting !== 'boolean'
  ) throw new Error('invalid daemon restart owner')
  if (!owner.restarting) return undefined
  const proof = await new Promise<string | undefined>((resolve) => {
    const socket = createConnection(join(dir, 'daemon-restart.sock'))
    let received = ''
    socket.setEncoding('utf8')
    socket.setTimeout(1000)
    socket.on('data', (bytes) => { received += bytes })
    socket.on('end', () => { resolve(received); socket.destroy() })
    socket.on('error', () => { resolve(undefined); socket.destroy() })
    socket.on('timeout', () => { resolve(undefined); socket.destroy() })
  })
  return proof === owner.token ? { token: owner.token } : undefined
}
