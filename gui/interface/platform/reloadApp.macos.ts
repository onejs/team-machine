import { flushPersistedState } from '~/interface/tm/persistLifecycle'
import { reloadWindow } from './reloadWindow'

// the Mac host has no update runtime to reload through; it reloads the window's js instead.
export async function reloadApp(): Promise<void> {
  await flushPersistedState()
  reloadWindow()
}
