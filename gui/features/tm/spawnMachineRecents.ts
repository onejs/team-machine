import { createRecentsStore } from './spawnRecentsModel'

const store = createRecentsStore({
  webKey: 'agentbus:spawn-machine-recents',
  nativeKey: 'agentbus.spawnMachineRecents',
})

export const recordSpawnMachineUse = store.record
export const useSpawnMachineRecents = store.useRecents
