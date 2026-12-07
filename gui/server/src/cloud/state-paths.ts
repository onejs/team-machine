import { homedir } from 'node:os'
import { isAbsolute, join } from 'node:path'

export function teamMachineStateDir(
  environment: Readonly<Record<string, string | undefined>> = process.env,
) {
  const configured = environment.TM_HOME
  if (configured !== undefined) {
    if (!isAbsolute(configured)) throw new Error('TM_HOME must be an absolute path')
    return configured
  }
  return join(homedir(), '.team-machine')
}
