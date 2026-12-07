import { isFixtureLaunch } from './env'
import { IS_MACOS } from './platform'

export const DEV_DEFAULT_TEAM_MACHINE_URL = 'http://127.0.0.1:7777'

export function platformDefaultTeamMachineUrl() {
  return IS_MACOS && isFixtureLaunch() ? '' : DEV_DEFAULT_TEAM_MACHINE_URL
}
