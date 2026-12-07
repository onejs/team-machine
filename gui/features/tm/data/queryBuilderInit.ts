import { createBuilder } from 'limesync/zero'

import { teamMachineZeroSchema } from '../zeroSchema'

export function initZqlBuilder() {
  return createBuilder(teamMachineZeroSchema)
}
