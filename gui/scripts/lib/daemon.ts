import { readFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { join } from 'node:path'
import { daemonHomePath } from '../../../scripts/lib/daemon-home'

export type ServeInfo = {
  addr: string
  token?: string | null
}

export function defaultServeInfoPath(home = process.env.TM_HOME ?? join(homedir(), '.team-machine')): string {
  return process.env.TM_SERVE_INFO ?? daemonHomePath(home, 'serve.info')
}

export function readServeInfo(path = defaultServeInfoPath()): ServeInfo {
  return JSON.parse(readFileSync(path, 'utf8')) as ServeInfo
}

export function readOptionalServeToken(path = defaultServeInfoPath()): string | undefined {
  try {
    return readServeInfo(path).token ?? undefined
  } catch {
    return undefined
  }
}

export function daemonBaseUrl(info: Pick<ServeInfo, 'addr'>): string {
  return `http://${info.addr.replace(/^0\.0\.0\.0/, '127.0.0.1')}`
}
